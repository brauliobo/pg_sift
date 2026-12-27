use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::{HostBufFile, HostRel, SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_stringinfo_append, sift_host_zstd_decompress};
use crate::f2::cube::abi::{SiftScopeSectionC, StringInfoDataC};
use crate::shared::CSiftPartTailView;
use crate::shared::CSiftPartitionEntry;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

use super::super::scan_storage::CSiftScopeStorage;
use super::super::store_structs::{CManifestRead, CSecInput};
use super::super::structs::CScopeParts;

pub(crate) unsafe fn sift_pg_mcxt_create(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
    small_sizes: bool,
    out: *mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p2 = core::ptr::null_mut();
    unsafe {
        *out = ptr::null_mut();
        let st = super::pg_access::sift_f2s_pg_alloc_set_context_create_internal(
            parent,
            name.cast_mut().cast(),
            u64::from(small_sizes),
            &raw mut a_p2,
            err,
        );
        *out = a_p2;
        st
    }
}
pub(crate) unsafe fn sift_pg_mcxt_create_exact(
    parent: *mut sift_abi::HostMemCtx,
    name: *const c_char,
    out: &mut *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p2 = core::ptr::null_mut();
    unsafe {
        *out = ptr::null_mut();
        let st = super::pg_access::sift_f2s_pg_mem_allocset_exact_create(
            parent,
            name.cast_mut().cast(),
            &raw mut a_p2,
            err,
        );
        *out = a_p2;
        st
    }
}
pub(crate) unsafe fn sift_pg_cache_create_cx<T>(
    name: *const c_char,
    cx_out: &mut *mut T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p2 = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_cache_create_context_in(
            name.cast_mut().cast(),
            &raw mut a_p2,
            err,
        )
    };
    *cx_out = a_p2.cast();
    st
}
pub(crate) unsafe fn sift_pg_mem_delete_release(
    cx: *mut sift_abi::HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_mem_delete_release(cx, err) }
}
pub(crate) unsafe fn sift_pg_w5b_mcxt_reg_cb(
    cx: *mut sift_abi::HostMemCtx,
    fn_cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_memory_context_alloc_zero(
            cx,
            fn_cb as usize as *mut c_void,
            arg,
            0,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_bridge_register_mcxt(
    cx: *mut sift_abi::HostMemCtx,
    owner: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_memory_context_alloc_zero(
            cx,
            core::ptr::null_mut(),
            owner.cast_mut(),
            1,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6b_alloc_huge(
    sz: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p0 = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_memory_context_alloc_huge(
            sz as u64,
            u64::from(zero),
            &raw mut a_p0,
            err,
        )
    };
    unsafe { *out = a_p0 };
    st
}
pub(crate) unsafe fn sift_pg_w5a_mcxt_alloc_huge(
    bytes: usize,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w6b_alloc_huge(bytes, false, out, err) }
}
pub(crate) unsafe fn sift_pg_w6b_repalloc_huge(
    p: *mut c_void,
    sz: usize,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p0 = core::ptr::null_mut();
    let st =
        unsafe { super::pg_access::sift_f2s_pg_repalloc_huge(p, sz as u64, &raw mut a_p0, err) };
    *out = a_p0;
    st
}
pub(crate) unsafe fn sift_pg_w5a_batch_alloc(
    p: *mut CScopeParts,
    cx: *mut sift_abi::HostMemCtx,
    size: usize,
    out: &mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let bm = unsafe { (*p).batch_mem };
    if !bm.is_null() {
        let mut ma_u1: u64 = 0;
        crate::try_status!(unsafe {
            super::pg_access::sift_f2s_pg_mem_used_fuse_par_merge_worker(bm, &raw mut ma_u1, err)
        });
        let used = ma_u1 as usize;
        // SiftMemTracker.hard_limit is at byte offset 40 (name:0, root_cx:8, cls:16, budget:24, soft_limit:32, hard_limit:40)
        let hard = unsafe { *(bm.byte_add(40).cast::<usize>()) };
        if size > hard || used > hard - size {
            return unsafe {
                super::pg_access::sift_f2s_pg_error_w5a_batch_alloc(size as u64, err)
            };
        }
    }
    let mut a_p2 = core::ptr::null_mut();
    let st =
        unsafe { super::pg_access::sift_f2s_pg_mem_alloc(bm, cx, size as u64, &raw mut a_p2, err) };
    *out = a_p2.cast();
    st
}
pub(crate) unsafe fn sift_pg_w5b_mem_init(
    mem: *mut c_void,
    name: *const c_char,
    denom: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_mem_init(i64::from(denom), mem, name.cast_mut().cast(), err)
    }
}
pub(crate) unsafe fn sift_pg_stringinfo_init(si: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_init_string_info(si, err) }
}
pub(crate) unsafe fn sift_pg_stringinfo_init_set(
    si: *mut c_void,
    data: *const u8,
    len: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { sift_pg_stringinfo_init(si, err) });
    unsafe { sift_host_stringinfo_append(si, data, len as usize, err) }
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
    unsafe {
        super::pg_access::sift_f2s_pg_explain_property_uinteger(
            es,
            name.cast_mut().cast(),
            val,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_xs_prop_text(
    es: *mut c_void,
    name: *const c_char,
    val: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_explain_property_text(
            es,
            name.cast_mut().cast(),
            val.cast_mut().cast(),
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_xs_group(
    es: *mut c_void,
    name: *const c_char,
    open: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if open {
            super::pg_access::sift_f2s_pg_explain_open_group(es, name.cast_mut().cast(), err)
        } else {
            super::pg_access::sift_f2s_pg_explain_close_group(es, name.cast_mut().cast(), err)
        }
    }
}

/* ---- BufFile / FileSet / Spill / Spool / Colz / Part / Manifest / Horizon ---- */

pub(crate) unsafe fn sift_pg_spool_new_file(
    mem: *mut c_void,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rcx = unsafe { (*(mem.cast::<super::super::pg_leaf::MemTrackerPrefix>())).root_cx };
    let mut a_p3 = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_spool_new_file(rcx.cast(), mem, &raw mut a_p3, err)
    };
    unsafe { *file_out = a_p3 };
    st
}
pub(crate) unsafe fn sift_pg_buffile_create_temp(
    mcxt: *mut sift_abi::HostMemCtx,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3 = core::ptr::null_mut();
    unsafe {
        *out = ptr::null_mut();
        let st = super::pg_access::sift_f2s_pg_spool_new_file(
            mcxt.cast(),
            core::ptr::null_mut(),
            &raw mut a_p3,
            err,
        );
        *out = a_p3;
        st
    }
}
pub(crate) unsafe fn sift_pg_w6b_buffile_create_temp(
    out: &mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_buffile_create_temp(ptr::null_mut(), out, err) }
}
pub(crate) unsafe fn sift_pg_fs_create(
    mcxt: *mut sift_abi::HostMemCtx,
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3 = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_fs_create(
            mcxt,
            fs,
            name.cast_mut().cast(),
            1,
            &raw mut a_p3,
            err,
        )
    };
    unsafe { *file_out = a_p3 };
    st
}
pub(crate) unsafe fn sift_pg_fs_open(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    file_out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3: *mut HostBufFile = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_fs_open(
            core::ptr::null_mut(),
            fs,
            name.cast_mut().cast(),
            1,
            &raw mut a_p3,
            err,
        )
    };
    unsafe { *file_out = a_p3 };
    st
}
pub(crate) unsafe fn sift_pg_w6b_buffile_create_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3: *mut HostBufFile = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_fs_create(
            core::ptr::null_mut(),
            fs,
            name.cast_mut().cast(),
            0,
            &raw mut a_p3,
            err,
        )
    };
    unsafe { *out = a_p3 };
    st
}
pub(crate) unsafe fn sift_pg_w6b_buffile_open_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3: *mut HostBufFile = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_fs_open(
            core::ptr::null_mut(),
            fs,
            name.cast_mut().cast(),
            0,
            &raw mut a_p3,
            err,
        )
    };
    unsafe { *out = a_p3 };
    st
}
pub(crate) unsafe fn sift_pg_buffile_write(
    f: *mut HostBufFile,
    data: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_buffile_write(f, data.cast_mut(), len, err) }
}
pub(crate) unsafe fn sift_pg_buffile_read_exact(
    f: *mut HostBufFile,
    dst: *mut c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_buf_file_read_exact(f, dst, len, err) }
}
pub(crate) unsafe fn sift_pg_buffile_close(
    f: *mut *mut HostBufFile,
    unwind: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_buf_file_export_file_set(f.cast(), u64::from(unwind), err)
    }
}
pub(crate) unsafe fn sift_pg_fileset_export_close(
    f: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_buf_file_export_file_set(f.cast(), 2, err) }
}
pub(crate) unsafe fn sift_pg_fileset_create_parts(
    fs: *mut sift_abi::PgSharedFileSet,
    out: &mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *out = ptr::null_mut();

    crate::try_status!(unsafe {
        super::pg_access::sift_f2s_pg_palloc_object(
            fs,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            0,
            err,
        )
    });
    unsafe { sift_pg_w6b_buffile_create_fs(fs, c"parts".as_ptr(), out, err) }
}
pub(crate) unsafe fn sift_pg_fileset_open_parts_rd(
    parent_cx: *mut sift_abi::HostMemCtx,
    fs: *mut sift_abi::PgSharedFileSet,
    out: *mut *mut HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p3 = core::ptr::null_mut();
    unsafe {
        *out = ptr::null_mut();
        let st = super::pg_access::sift_f2s_pg_fs_open(
            parent_cx.cast(),
            fs,
            c"parts".as_ptr().cast_mut().cast(),
            0,
            &raw mut a_p3,
            err,
        );
        *out = a_p3;
        st
    }
}
pub(crate) unsafe fn sift_pg_spill_op(
    w: *mut c_void,
    op: i32,
    f: *mut HostBufFile,
    mcxt: *mut sift_abi::HostMemCtx,
    off: u64,
    in_bytes: *const c_void,
    out_bytes: *mut c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        match op {
            0 => super::pg_access::sift_f2s_pg_scope_spill_init(w, f.cast(), mcxt, err),
            1 => super::pg_access::sift_f2s_pg_scope_spill_append(w, in_bytes.cast_mut(), len, err),
            2 => super::pg_access::sift_f2s_pg_scope_spill_seal(w, err),
            3 => super::pg_access::sift_f2s_pg_scope_spill_seek(w, off, err),
            4 => super::pg_access::sift_f2s_pg_scope_spill_position(w, f.cast(), off, err),
            5 => super::pg_access::sift_f2s_pg_scope_spill_read(w, out_bytes, off, len, err),
            6 => super::pg_access::sift_f2s_pg_scope_spill_free(w, err),
            _ => unreachable!(),
        }
    }
}
pub(crate) unsafe fn sift_pg_colz_require(
    alg: i32,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_colz_require(i64::from(alg), what.cast_mut().cast(), err)
    }
}
pub(crate) unsafe extern "C" fn sift_pg_w5b_colz_zstd_decomp(
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { sift_pg_colz_require(2, c"scope route chunk".as_ptr(), err) });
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
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_u2: u64 = 0;
    unsafe {
        *ok_out = false;
        let st = super::pg_access::sift_f2s_pg_opt_stream_verify_v2(
            pay.cast_mut().cast(),
            dir.cast_mut().cast(),
            u64::from(magic),
            &raw mut a_u2,
            err,
        );
        *ok_out = a_u2 != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_spool_write_row<R>(
    spool: *mut c_void,
    row: *const R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_spool_write(
            spool,
            row.cast_mut().cast(),
            core::mem::size_of::<R>() as u64,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_spool_rewind(spool: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_spool_rewind(spool, err) }
}
pub(crate) unsafe fn sift_pg_spool_read_row<R>(
    spool: *mut c_void,
    row: *mut R,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_spool_read(
            spool,
            row.cast(),
            core::mem::size_of::<R>() as u64,
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_part_write_one(
    rel: *mut HostRel,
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
    unsafe {
        super::pg_access::sift_f2s_pg_xid_to_fxid(
            -1,
            rel.cast(),
            data.cast_mut(),
            fill.map_or(ptr::null_mut(), |g| g as usize as *mut c_void),
            fill_arg,
            desc_out,
            part_gen,
            u64::from(tag),
            u64::from(flags),
            len,
            1,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_part_write_scope(
    rel: *mut HostRel,
    gen_id: u64,
    secs: *const CSecInput,
    nsec: i32,
    nkeys: u32,
    bulk_tail: bool,
    desc_out: *mut CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_xid_to_fxid(
            i64::from(nsec),
            rel.cast(),
            secs.cast_mut().cast(),
            desc_out.cast(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            gen_id,
            u64::from(nkeys),
            0,
            0,
            u64::from(bulk_tail),
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5a_part_set_read_page(
    part: *mut sift_pg_col::host::types::CSiftPart,
    install_new: bool,
    saved_rp: &mut *mut c_void,
    saved_mask: &mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p1 = core::ptr::null_mut();
    let mut a_u2: u64 = 0;
    let st = unsafe {
        super::pg_access::sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(
            part,
            if install_new {
                ptr::null_mut()
            } else {
                *saved_rp
            },
            u64::from(install_new),
            if install_new {
                0
            } else {
                u64::from(*saved_mask)
            },
            &raw mut a_p1,
            &raw mut a_u2,
            err,
        )
    };
    if install_new {
        *saved_rp = a_p1;
        *saved_mask = a_u2 as u8;
    }
    st
}
pub(crate) unsafe fn sift_pg_manifest_new_gen(
    rel: *mut HostRel,
    count: u64,
    out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_u2: u64 = 0;
    let st = unsafe {
        super::pg_access::sift_f2s_pg_manifest_new_gen(rel.cast(), count, &raw mut a_u2, err)
    };
    *out = a_u2;
    st
}
pub(crate) unsafe fn sift_pg_manifest_read_parts(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    parts_out: &mut *mut CSiftPartDesc,
    np_out: &mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_i0: i64 = 0;
    let mut a_p2 = core::ptr::null_mut();
    unsafe {
        *parts_out = ptr::null_mut();
        *np_out = 0;
        let st = super::pg_access::sift_f2s_pg_manifest_read_parts(
            rel.cast(),
            e.cast_mut().cast(),
            &raw mut a_i0,
            &raw mut a_p2,
            err,
        );
        *parts_out = a_p2.cast();
        *np_out = a_i0 as i32;
        st
    }
}
pub(crate) unsafe fn sift_pg_manifest_read_range(
    rel: *mut HostRel,
    mr_out: *mut CManifestRead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_manifest_read_range(rel.cast(), mr_out.cast(), err) }
}
pub(crate) unsafe fn sift_pg_struct_walk_partitions(
    rel: *mut HostRel,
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
    let mut a_u2: u64 = 0;
    let mut a_u4: u64 = 0;
    let st = unsafe {
        super::pg_access::sift_f2s_pg_struct_read_begin(
            rel.cast(),
            cb as usize as *mut c_void,
            arg,
            0,
            0,
            &raw mut a_u2,
            &raw mut a_u4,
            err,
        )
    };
    unsafe { *version_out = a_u2 };
    st
}
pub(crate) unsafe fn sift_pg_tail_write_preferred(
    rel: *mut HostRel,
    to: *const CSiftExtent,
    nto: i32,
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::pg_access::sift_f2s_pg_tail_write_preferred(
            i64::from(nto),
            rel.cast(),
            to.cast_mut().cast(),
            cb as usize as *mut c_void,
            arg,
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_horizon_u64(
    rel: *mut HostRel,
    hz_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_u1: u64 = 0;
    unsafe {
        *hz_out = 0;
        let st = super::pg_access::sift_f2s_pg_horizon_u64(rel.cast(), &raw mut a_u1, err);
        *hz_out = a_u1;
        st
    }
}
pub(crate) unsafe fn sift_pg_horizon_vac_begin(
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_horizon_vacuum_read_begin(rel.cast(), err) }
}
pub(crate) unsafe fn sift_pg_bridge_pin_rel(
    rel: *mut HostRel,
    lock_rel_out: *mut u64,
    subxid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_u1: u64 = 0;
    let mut a_u2: u64 = 0;
    let st = unsafe {
        super::pg_access::sift_f2s_pg_xact_touch_bridge_pin_rel(
            rel.cast(),
            &raw mut a_u1,
            &raw mut a_u2,
            err,
        )
    };
    unsafe {
        *lock_rel_out = a_u1;
        *subxid_out = a_u2 as u32;
    }
    st
}
pub(crate) unsafe fn sift_pg_w6b_vacuum_delay_point(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_vacuum_delay_point(err) }
}
pub(crate) unsafe fn sift_pg_w6b_pace_pay(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { super::pg_access::sift_f2s_pg_f2_pace_pay(err) }
}
pub(crate) unsafe fn sift_pg_w6a_bridge_shm(
    create: bool,
    payload_bytes: usize,
    payload_out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a_p0 = core::ptr::null_mut();
    let st = unsafe {
        super::pg_access::sift_f2s_pg_maxalign(
            u64::from(create),
            payload_bytes as u64,
            &raw mut a_p0,
            err,
        )
    };
    *payload_out = a_p0;
    st
}
pub(crate) unsafe fn sift_pg_w4_scope_am_options<O>(
    rel: *mut HostRel,
    out: *mut O,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::pg_storage::sift_f2s_pg_scope_am_options(rel.cast(), out.cast(), err) }
}
pub(crate) unsafe fn sift_pg_scope_am_ref(
    st: *const CSiftScopeStorage,
    out: *mut CSiftManifestScopeRef,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *found_out = false;
        super::host_try_copy(err, || {
            *found_out = super::super::am_rt::sift_scope_am_ref(st.cast(), out)
        })
    }
}
