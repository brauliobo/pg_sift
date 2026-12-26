//! Thin Rust leaf wrappers backed by `sift_f2s_pg_query`, `sift_f2s_pg_op_a`,
//! `sift_f2s_phase_visit`, `pl_cte_leaf`, `c_host`, and Rust-owned statics.

#![allow(unused_imports)]
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftColDef, CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::c_host::{sift_host_stringinfo_append, sift_host_zstd_decompress};
use crate::f2::cube::abi::{SiftScopeSectionC, StringInfoDataC};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use crate::planner_ir_ffi::pl_cte_leaf::{p_bms_add, p_list_len, p_list_nth, p_list_nth_int};

use super::super::caches::{CProbeEnv, CSiftScopeSpan};
use super::super::cfg_structs::{CColDef, CF2Store, CScopeSpec};
#[cfg(feature = "testing")]
use super::super::chunk_tree_types::sift_f2_scope_chunk_stats;
use super::super::misc_utils::{CParBgPolicyEnv, sift_scope_xs, xs_on};
use super::super::scan_storage::CSiftScopeStorage;
use super::super::store_structs::{CManifestRead, CSiftSecInput};
use super::super::structs::CScopeParts;
use super::super::w6_structs::{CScopeOptions, with_refreshes};
use super::{F2ScopeArgs, pg_a, pg_err_a, pg_q, pg_q_p, pg_q0, sift_f2s_phase_visit};

#[allow(unused_imports)]
use super::leaves_a::*;

pub(crate) unsafe fn sift_pg_mcxt_create(
    parent: *mut c_void,
    name: *const c_char,
    small_sizes: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = parent;
    a.p[1] = name.cast_mut().cast();
    a.u[1] = u64::from(small_sizes);
    unsafe {
        *out = ptr::null_mut();
        let st = pg_a(10, &mut a, err);
        *out = a.p[2];
        st
    }
}
pub(crate) unsafe fn sift_pg_mcxt_create_exact(
    parent: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = parent;
    a.p[1] = name.cast_mut().cast();
    unsafe {
        *out = ptr::null_mut();
        let st = pg_a(10, &mut a, err);
        *out = a.p[2];
        st
    }
}
pub(crate) unsafe fn sift_pg_cache_create_cx<T>(
    name: *const c_char,
    cx_out: *mut *mut T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = name.cast_mut().cast();
    let st = unsafe { pg_a(10, &mut a, err) };
    unsafe { *cx_out = a.p[2].cast() };
    st
}
pub(crate) unsafe fn sift_pg_mem_delete_release(
    cx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = cx;
    unsafe { pg_a(10, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w5b_mcxt_reg_cb(
    cx: *mut c_void,
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = cx;
    a.p[1] = fn_cb as usize as *mut c_void;
    a.p[2] = arg;
    unsafe { pg_a(10, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_bridge_register_mcxt(
    cx: *mut c_void,
    owner: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.u[1] = 1;
    a.p[0] = cx;
    a.p[2] = owner.cast_mut();
    unsafe { pg_a(10, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6b_alloc_huge(
    sz: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[1] = sz as u64;
    a.u[2] = u64::from(zero);
    let st = unsafe { pg_a(11, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w5a_mcxt_alloc_huge(
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w6b_alloc_huge(bytes, false, out, err) }
}
pub(crate) unsafe fn sift_pg_w6b_repalloc_huge(
    p: *mut c_void,
    sz: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = p;
    a.u[1] = sz as u64;
    let st = unsafe { pg_a(11, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w5a_batch_alloc(
    p: *mut CScopeParts,
    cx: *mut c_void,
    size: usize,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bm = unsafe { (*p).batch_mem };
    if !bm.is_null() {
        let mut ma = F2ScopeArgs::default();
        ma.u[0] = 5;
        ma.p[0] = bm;
        let st = unsafe { pg_a(11, &mut ma, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let used = ma.u[1] as usize;
        // SiftMemTracker.hard_limit is at byte offset 40 (name:0, root_cx:8, cls:16, budget:24, soft_limit:32, hard_limit:40)
        let hard = unsafe { *(bm.cast::<u8>().add(40).cast::<usize>()) };
        if size > hard || used > hard - size {
            return unsafe { pg_err_a(14, ptr::null(), ptr::null(), size as u64, 0, 0, err) };
        }
    }
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = bm;
    a.p[1] = cx;
    a.u[1] = size as u64;
    let st = unsafe { pg_a(11, &mut a, err) };
    unsafe { *out = a.p[2].cast() };
    st
}
pub(crate) unsafe fn sift_pg_w5b_mem_init(
    mem: *mut c_void,
    name: *const c_char,
    denom: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = mem;
    a.p[1] = name.cast_mut().cast();
    a.i[0] = i64::from(denom);
    unsafe { pg_a(11, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_stringinfo_init(si: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = si;
    unsafe { pg_a(12, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_stringinfo_init_set(
    si: *mut c_void,
    data: *const u8,
    len: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { sift_pg_stringinfo_init(si, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_host_stringinfo_append(si, data.cast(), len as usize, err) }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_pg_w6a_si_append(
    d: *mut StringInfoDataC,
    data: *const c_void,
    len: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_host_stringinfo_append(d.cast(), data.cast(), len as usize, err) }
}
pub(crate) unsafe fn sift_pg_xs_prop_u64(
    es: *mut c_void,
    name: *const c_char,
    val: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = es;
    a.p[1] = name.cast_mut().cast();
    a.u[1] = val;
    unsafe { pg_a(13, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_xs_prop_text(
    es: *mut c_void,
    name: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = es;
    a.p[1] = name.cast_mut().cast();
    a.p[2] = val.cast_mut().cast();
    unsafe { pg_a(13, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_xs_group(
    es: *mut c_void,
    name: *const c_char,
    open: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = if open { 2 } else { 3 };
    a.p[0] = es;
    a.p[1] = name.cast_mut().cast();
    unsafe { pg_a(13, &mut a, err) }
}

/* ---- BufFile / FileSet / Spill / Spool / Colz / Part / Manifest / Horizon ---- */

pub(crate) unsafe fn sift_pg_spool_new_file(
    mem: *mut c_void,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rcx = unsafe { (*(mem.cast::<super::super::pg_leaf::MemTrackerPrefix>())).root_cx };
    let mut a = F2ScopeArgs::default();
    a.p[0] = rcx;
    a.p[1] = mem;
    let st = unsafe { pg_a(20, &mut a, err) };
    unsafe { *file_out = a.p[3].cast() };
    st
}
pub(crate) unsafe fn sift_pg_buffile_create_temp(
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = mcxt;
    unsafe {
        *out = ptr::null_mut();
        let st = pg_a(20, &mut a, err);
        *out = a.p[3];
        st
    }
}
pub(crate) unsafe fn sift_pg_w6b_buffile_create_temp(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_buffile_create_temp(ptr::null_mut(), out, err) }
}
pub(crate) unsafe fn sift_pg_fs_create(
    mcxt: *mut c_void,
    fs: *mut c_void,
    name: *const c_char,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.u[1] = 1;
    a.p[0] = mcxt;
    a.p[1] = fs;
    a.p[2] = name.cast_mut().cast();
    let st = unsafe { pg_a(20, &mut a, err) };
    unsafe { *file_out = a.p[3].cast() };
    st
}
pub(crate) unsafe fn sift_pg_fs_open(
    fs: *mut c_void,
    name: *const c_char,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.u[1] = 1;
    a.p[1] = fs;
    a.p[2] = name.cast_mut().cast();
    let st = unsafe { pg_a(20, &mut a, err) };
    unsafe { *file_out = a.p[3].cast() };
    st
}
pub(crate) unsafe fn sift_pg_w6b_buffile_create_fs(
    fs: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[1] = fs;
    a.p[2] = name.cast_mut().cast();
    let st = unsafe { pg_a(20, &mut a, err) };
    unsafe { *out = a.p[3] };
    st
}
pub(crate) unsafe fn sift_pg_w6b_buffile_open_fs(
    fs: *mut c_void,
    name: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[1] = fs;
    a.p[2] = name.cast_mut().cast();
    let st = unsafe { pg_a(20, &mut a, err) };
    unsafe { *out = a.p[3] };
    st
}
pub(crate) unsafe fn sift_pg_buffile_write(
    f: *mut c_void,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = f;
    a.p[1] = data.cast_mut();
    a.u[1] = len;
    unsafe { pg_a(20, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_buffile_read_exact(
    f: *mut c_void,
    dst: *mut c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = f;
    a.p[1] = dst;
    a.u[1] = len;
    unsafe { pg_a(20, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_buffile_close(
    f: *mut *mut c_void,
    unwind: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.u[1] = u64::from(unwind);
    a.p[0] = f.cast();
    unsafe { pg_a(20, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_fileset_export_close(
    f: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.u[1] = 2;
    a.p[0] = f.cast();
    unsafe { pg_a(20, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_fileset_create_parts(
    fs: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = ptr::null_mut() };
    let mut a = F2ScopeArgs::default();
    a.p[0] = fs;
    let st = unsafe { pg_a(21, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe { sift_pg_w6b_buffile_create_fs(fs, c"parts".as_ptr(), out, err) }
}
pub(crate) unsafe fn sift_pg_fileset_open_parts_rd(
    parent_cx: *mut c_void,
    fs: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = parent_cx;
    a.p[1] = fs;
    a.p[2] = c"parts".as_ptr().cast_mut().cast();
    unsafe {
        *out = ptr::null_mut();
        let st = pg_a(20, &mut a, err);
        *out = a.p[3];
        st
    }
}
pub(crate) unsafe fn sift_pg_spill_op(
    w: *mut c_void,
    op: i32,
    f: *mut HostBufFile,
    mcxt: *mut c_void,
    off: u64,
    in_bytes: *const c_void,
    out_bytes: *mut c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = op as u64;
    a.p[0] = w;
    a.p[1] = match op {
        1 => in_bytes.cast_mut(),
        5 => out_bytes,
        _ => f.cast(),
    };
    a.p[2] = mcxt;
    a.u[1] = if op == 1 { len } else { off };
    a.u[2] = len;
    unsafe { pg_a(22, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_colz_require(
    alg: i32,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 7;
    a.i[0] = i64::from(alg);
    a.p[0] = what.cast_mut().cast();
    unsafe { pg_a(22, &mut a, err) }
}
pub(crate) unsafe extern "C" fn sift_pg_w5b_colz_zstd_decomp(
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { sift_pg_colz_require(2, c"scope route chunk".as_ptr(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st2 = unsafe { sift_host_zstd_decompress(src, clen, dst, rawlen, err) };
    unsafe { *ok_out = st2 == SiftStatus::Ok };
    if st2 == SiftStatus::Ok {
        SiftStatus::Ok
    } else {
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_pg_opt_stream_verify_v2(
    pay: *const SiftScopeSectionC,
    dir: *const SiftScopeSectionC,
    magic: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = pay.cast_mut().cast();
    a.p[1] = dir.cast_mut().cast();
    a.u[1] = u64::from(magic);
    unsafe {
        *ok_out = false;
        let st = pg_a(22, &mut a, err);
        *ok_out = a.u[2] != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_spool_write_row<R>(
    spool: *mut c_void,
    row: *const R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = spool;
    a.p[1] = row.cast_mut().cast();
    a.u[1] = core::mem::size_of::<R>() as u64;
    unsafe { pg_a(22, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_spool_rewind(spool: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 11;
    a.p[0] = spool;
    unsafe { pg_a(22, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_spool_read_row<R>(
    spool: *mut c_void,
    row: *mut R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    a.p[0] = spool;
    a.p[1] = row.cast();
    a.u[1] = core::mem::size_of::<R>() as u64;
    unsafe { pg_a(22, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_part_write_one(
    rel: *mut c_void,
    part_gen: u64,
    tag: u16,
    flags: u16,
    data: *const c_void,
    len: u64,
    fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    fill_arg: *mut c_void,
    desc_out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = data.cast_mut();
    a.p[2] = fill.map_or(ptr::null_mut(), |g| g as usize as *mut c_void);
    a.p[3] = fill_arg;
    a.p[4] = desc_out;
    a.u[1] = part_gen;
    a.u[2] = u64::from(tag);
    a.u[3] = u64::from(flags);
    a.u[4] = len;
    a.u[5] = 1;
    a.i[0] = -1;
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_part_write_scope(
    rel: *mut c_void,
    gen_id: u64,
    secs: *const CSiftSecInput,
    nsec: i32,
    nkeys: u32,
    bulk_tail: bool,
    desc_out: *mut CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = secs.cast_mut().cast();
    a.p[2] = desc_out.cast();
    a.u[1] = gen_id;
    a.u[2] = u64::from(nkeys);
    a.u[5] = u64::from(bulk_tail);
    a.i[0] = i64::from(nsec);
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w5a_part_set_read_page(
    part: *mut c_void,
    install_new: bool,
    saved_rp: *mut *mut c_void,
    saved_mask: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = part;
    a.u[1] = u64::from(install_new);
    if !install_new {
        unsafe {
            a.p[1] = *saved_rp;
            a.u[2] = u64::from(*saved_mask);
        }
    }
    let st = unsafe { pg_a(30, &mut a, err) };
    if install_new {
        unsafe {
            *saved_rp = a.p[1];
            *saved_mask = a.u[2] as u8;
        }
    }
    st
}
pub(crate) unsafe fn sift_pg_manifest_new_gen(
    rel: *mut c_void,
    count: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = rel;
    a.u[1] = count;
    let st = unsafe { pg_a(30, &mut a, err) };
    unsafe { *out = a.u[2] };
    st
}
pub(crate) unsafe fn sift_pg_manifest_read_parts(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    parts_out: *mut *mut CSiftPartDesc,
    np_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = rel;
    a.p[1] = e.cast_mut().cast();
    unsafe {
        *parts_out = ptr::null_mut();
        *np_out = 0;
        let st = pg_a(30, &mut a, err);
        *parts_out = a.p[2].cast();
        *np_out = a.i[0] as i32;
        st
    }
}
pub(crate) unsafe fn sift_pg_manifest_read_range(
    rel: *mut c_void,
    mr_out: *mut CManifestRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.p[0] = rel;
    a.p[1] = mr_out.cast();
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_struct_walk_partitions(
    rel: *mut c_void,
    cb: unsafe extern "C" fn(
        *mut c_void,
        *const CSiftPartitionEntry,
        *const CSiftPartTailView,
        u64,
        *mut c_void,
    ) -> bool,
    arg: *mut c_void,
    version_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.p[0] = rel;
    a.p[1] = cb as usize as *mut c_void;
    a.p[2] = arg;
    let st = unsafe { pg_a(30, &mut a, err) };
    unsafe { *version_out = a.u[2] };
    st
}
pub(crate) unsafe fn sift_pg_tail_write_preferred(
    rel: *mut c_void,
    to: *const CSiftExtent,
    nto: i32,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 7;
    a.p[0] = rel;
    a.p[1] = to.cast_mut().cast();
    a.p[2] = cb as usize as *mut c_void;
    a.p[3] = arg;
    a.i[0] = i64::from(nto);
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_horizon_u64(
    rel: *mut c_void,
    hz_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = rel;
    unsafe {
        *hz_out = 0;
        let st = pg_a(30, &mut a, err);
        *hz_out = a.u[1];
        st
    }
}
pub(crate) unsafe fn sift_pg_horizon_vac_begin(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 9;
    a.p[0] = rel;
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_bridge_pin_rel(
    rel: *mut c_void,
    lock_rel_out: *mut u64,
    subxid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 10;
    a.p[0] = rel;
    let st = unsafe { pg_a(30, &mut a, err) };
    unsafe {
        *lock_rel_out = a.u[1];
        *subxid_out = a.u[2] as u32;
    }
    st
}
pub(crate) unsafe fn sift_pg_w6b_vacuum_delay_point(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 12;
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6b_pace_pay(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 13;
    unsafe { pg_a(30, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_shm(
    create: bool,
    payload_bytes: usize,
    payload_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 14;
    a.u[1] = u64::from(create);
    a.u[2] = payload_bytes as u64;
    let st = unsafe { pg_a(30, &mut a, err) };
    unsafe { *payload_out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w4_scope_am_options<O>(
    rel: *mut c_void,
    out: *mut O,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 15;
    a.p[0] = rel;
    a.p[1] = out.cast();
    unsafe { super::pg_b(31, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_scope_am_ref(
    st: *const CSiftScopeStorage,
    out: *mut CSiftManifestScopeRef,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        super::host_try_copy(
            || {
                *found_out = super::super::am_rt::sift_scope_am_ref(st.cast(), out.cast());
            },
            err,
        )
    }
}
