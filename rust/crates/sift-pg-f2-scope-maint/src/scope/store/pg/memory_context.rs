use super::{access, call_host_out};
use crate::scope::store::scan_storage::CSiftScopeStorage;
use crate::scope::store::structs::CScopeParts;
use crate::scope::store::types::{CManifestRead, CSecInput};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::{c_char, c_void};
use core::ptr::{self, NonNull};
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};
use sift_abi::format::SIFT_CC_ALG_ZSTD;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::colz;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::FileSetRef;
use sift_pg_base::string_info;
#[inline]
pub(crate) unsafe fn sift_pg_mcxt_create(
    parent: &HostMemCtx,
    name: *const c_char,
    small_sizes: bool,
    out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let mut a_p2 = core::ptr::null_mut();
        unsafe {
            *out = ptr::null_mut();
            let st = access::sift_f2s_pg_alloc_set_context_create_internal(
                parent.as_ptr(),
                name.cast(),
                u64::from(small_sizes),
                &raw mut a_p2,
                err,
            );
            *out = a_p2;
            st
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_mcxt_create_exact(
    parent: &HostMemCtx,
    name: *const c_char,
    out: &mut *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    *out = call_host_out(ptr::null_mut(), |p, err| unsafe {
        access::sift_f2s_pg_mem_allocset_exact_create(parent.as_ptr(), name.cast(), p, err)
    })?;
    Ok(())
}
pub(crate) unsafe fn sift_pg_cache_create_cx<T>(
    name: *const c_char,
    cx_out: &mut *mut T,
) -> Result<(), sift_host::SiftError> {
    *cx_out = call_host_out(ptr::null_mut(), |p, err| unsafe {
        access::sift_f2s_pg_cache_create_context_in(name.cast(), p, err)
    })?
    .cast();
    Ok(())
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_mem_delete_release(cx: *mut HostMemCtx) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_mem_delete_release(cx, err) });
    pub(crate) sift_pg_w5b_mcxt_reg_cb(cx: *mut HostMemCtx, fn_cb: unsafe extern "C" fn(*mut c_void), arg: *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_memory_context_alloc_zero(cx, (fn_cb as *const c_void).cast_mut(), arg, 0, err,) });
    pub(crate) sift_pg_bridge_register_mcxt(cx: *mut HostMemCtx, owner: *const c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_memory_context_alloc_zero(cx, core::ptr::null_mut(), owner.cast_mut(), 1, err,) });
    pub(crate) sift_pg_w6b_alloc_huge(sz: usize, zero: bool, out: &mut *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_memory_context_alloc_huge(sz as u64, u64::from(zero), out, err) });
    pub(crate) sift_pg_w5a_mcxt_alloc_huge(bytes: usize, out: &mut *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_w6b_alloc_huge(bytes, false, out);
    pub(crate) sift_pg_w6b_repalloc_huge(p: *mut c_void, sz: usize, out: &mut *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_repalloc_huge(p, sz as u64, out, err) });
}
pub(crate) unsafe fn sift_pg_w5a_batch_alloc(
    p: &CScopeParts,
    cx: &HostMemCtx,
    size: usize,
) -> Result<*mut c_char, sift_host::SiftError> {
    let bm = p.batch_mem;
    if !bm.is_null() {
        let mut ma_u1: u64 = 0;
        sift_pg_base::guard::call_host(|err| unsafe {
            access::sift_f2s_pg_mem_used_fuse_par_merge_worker(bm.cast(), &raw mut ma_u1, err)
        })?;
        let used = ma_u1 as usize;
        let hard = unsafe { (*bm).hard_limit };
        if size > hard || used > hard - size {
            return sift_pg_base::guard::call_host(|err| unsafe {
                access::sift_f2s_pg_error_w5a_batch_alloc(size as u64, err)
            })
            .map(|()| core::ptr::null_mut());
        }
    }
    let mut a_p2 = core::ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_mem_alloc(bm.cast(), cx.as_ptr(), size as u64, &raw mut a_p2, err)
    })?;
    Ok(a_p2.cast())
}
pub(crate) fn sift_pg_mem_init_within(
    mem: &mut sift_pg_base::abi::engine::CMemTracker,
    name: &'static core::ffi::CStr,
    cx: sift_pg_base::pg::McxtRef<'_>,
    bytes: usize,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: `mem` is exclusively borrowed, `name` is static, and `cx` is a live context.
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_mem_init_sub(core::ptr::from_mut(mem).cast(), name.as_ptr(), cx.as_ptr(), bytes as u64, err)
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5b_mem_init(mem: *mut c_void, name: *const c_char, denom: i32) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_mem_init(i64::from(denom), mem.cast(), name.cast(), err) });
    pub(crate) sift_pg_stringinfo_init(si: *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_init_string_info(si.cast(), err) });
}
#[inline]
pub(crate) unsafe fn sift_pg_stringinfo_init_set(
    si: *mut c_void,
    data: *const u8,
    len: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_stringinfo_init(si)?;
        string_info::append(si.cast(), opt_slice(data, len as usize))
    }
}
/* ---- BufFile / FileSet / Spill / Spool / Colz / Part / Manifest / Horizon ---- */
/// Starts a file set whose files go away with `memory`.
///
/// # Safety
/// `files` has the size and the alignment of a file set, and it lives as long as `memory` and longer than `'a`.
pub(crate) unsafe fn sift_pg_file_set_start<'a, T>(
    files: *mut T,
    memory: &HostMemCtx,
) -> Result<FileSetRef<'a>, sift_host::SiftError> {
    let set = NonNull::new(files.cast()).ok_or_else(|| sift_host::SiftError::invariant("a file set without memory"))?;
    // SAFETY: the caller answers for the memory.
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_file_set_init(files.cast(), memory.as_ptr(), 0, err)
    })?;
    // SAFETY: the set started, and it lives longer than `'a`.
    Ok(unsafe { FileSetRef::from_raw(set) })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_colz_require(alg: i32, what: *const c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_colz_require(i64::from(alg), what.cast(), err) });
}
pub(crate) unsafe fn sift_pg_w5b_colz_zstd_decomp(
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_colz_require(2, c"scope route chunk".as_ptr())? };
    let (src, dst) = unsafe { (crate::guard::opt_slice(src, clen), crate::guard::opt_slice_mut(dst, rawlen)) };
    unsafe { *ok_out = colz::decompress(SIFT_CC_ALG_ZSTD, src, dst).is_ok() };
    Ok(())
}
pub(crate) unsafe fn sift_pg_spool_write_row<R>(spool: *mut c_void, row: *const R) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_spool_write(spool.cast(), row.cast(), core::mem::size_of::<R>() as u64, err)
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_spool_rewind(spool: *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_spool_rewind(spool.cast(), err) });
}
pub(crate) unsafe fn sift_pg_spool_read_row<R>(spool: *mut c_void, row: *mut R) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_spool_read(spool.cast(), row.cast(), core::mem::size_of::<R>() as u64, err)
    })
}
pub(crate) unsafe fn sift_pg_part_write_one(
    rel: &HostRel,
    part_gen: u64,
    tag: u16,
    flags: u16,
    data: *const c_void,
    len: u64,
    fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    fill_arg: *mut c_void,
    desc_out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_xid_to_fxid(
            -1,
            rel.as_ptr().cast(),
            data.cast(),
            fill.map_or(ptr::null_mut(), |g| ((g as *const c_void).cast_mut()).cast()),
            fill_arg,
            desc_out.cast(),
            part_gen,
            u64::from(tag),
            u64::from(flags),
            len,
            1,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_part_write_scope(
    rel: &HostRel,
    gen_id: u64,
    secs: *const CSecInput,
    nsec: i32,
    nkeys: u32,
    bulk_tail: bool,
    desc_out: *mut CSiftPartDesc,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_xid_to_fxid(
            i64::from(nsec),
            rel.as_ptr().cast(),
            secs.cast(),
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
    })
}
pub(crate) unsafe fn sift_pg_w5a_part_set_read_page(
    part: *mut sift_pg_col::host::types::CSiftPart,
    install_new: bool,
    saved_rp: &mut *mut c_void,
    saved_mask: &mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        let mut a_u2: u64 = 0;
        let st = unsafe {
            access::sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(
                part,
                if install_new { ptr::null_mut() } else { *saved_rp },
                u64::from(install_new),
                if install_new { 0 } else { u64::from(*saved_mask) },
                &raw mut a_p1,
                &raw mut a_u2,
                err,
            )
        };
        if install_new {
            *saved_rp = a_p1.cast();
            *saved_mask = a_u2 as u8;
        }
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_manifest_new_gen(rel: *mut HostRel, count: u64, out: &mut u64) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_manifest_new_gen(rel.cast(), count, out, err) });
}
pub(crate) unsafe fn sift_pg_manifest_read_parts<'a>(
    rel: Option<&HostRel>,
    entry: &'a CSiftPartitionEntry,
) -> Result<Option<sift_pg_base::pg::PgSlice<'a, CSiftPartDesc>>, sift_host::SiftError> {
    let mut count = 0;
    let mut parts = ptr::null_mut();
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_manifest_read_parts(
            rel.map_or(ptr::null_mut(), |r| r.as_ptr()).cast(),
            ptr::from_ref(entry).cast(),
            &mut count,
            &mut parts,
            err,
        )
    })?;
    let raw = ptr::slice_from_raw_parts_mut(parts.cast(), count as usize);
    // SAFETY: the manifest reader returns a fresh palloc chunk or null for an empty partition.
    Ok(unsafe { sift_pg_base::pg::PgSlice::from_raw(raw) })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_manifest_read_range(rel: *mut HostRel, mr_out: *mut CManifestRead) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_manifest_read_range(rel.cast(), mr_out.cast(), err) });
}
pub(crate) unsafe fn sift_pg_struct_walk_partitions(
    rel: Option<&HostRel>,
    cb: unsafe extern "C" fn(
        *mut c_void,
        *const CSiftPartitionEntry,
        *const CSiftPartTailView,
        u64,
        *mut c_void,
    ) -> bool,
    arg: *mut c_void,
    version_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u2: u64 = 0;
        let mut a_u4: u64 = 0;
        let st = unsafe {
            access::sift_f2s_pg_struct_read_begin(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                (cb as *const c_void).cast_mut(),
                arg,
                0,
                0,
                &raw mut a_u2,
                &raw mut a_u4,
                err,
            )
        };
        *version_out = a_u2;
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_tail_write_preferred(rel: *mut HostRel, to: *const CSiftExtent, nto: i32, cb: unsafe extern "C" fn(*mut c_void), arg: *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_tail_write_preferred(i64::from(nto), rel.cast(), to.cast(), (cb as *const c_void).cast_mut(), arg, err,) });
}
#[inline]
pub(crate) unsafe fn sift_pg_horizon_u64(rel: Option<&HostRel>, hz_out: &mut u64) -> Result<(), sift_host::SiftError> {
    {
        sift_pg_base::guard::call_host(|err| {
            let mut a_u1: u64 = 0;
            unsafe {
                let st = access::sift_f2s_pg_horizon_u64(
                    rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
                    &raw mut a_u1,
                    err,
                );
                *hz_out = a_u1;
                st
            }
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_horizon_vac_begin(rel: *mut HostRel) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_horizon_vacuum_read_begin(rel.cast(), err) });
}
pub(crate) unsafe fn sift_pg_bridge_pin_rel(
    rel: &HostRel,
    lock_rel_out: &mut u64,
    subxid_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        let mut a_u2: u64 = 0;
        let st = unsafe {
            access::sift_f2s_pg_xact_touch_bridge_pin_rel(rel.as_ptr().cast(), &raw mut a_u1, &raw mut a_u2, err)
        };
        unsafe {
            *lock_rel_out = a_u1;
            *subxid_out = a_u2 as u32;
        }
        st
    })
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6b_vacuum_delay_point() -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_vacuum_delay_point(err) });
    pub(crate) sift_pg_w6b_pace_pay() -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_f2_pace_pay(err) });
    pub(crate) sift_pg_w6a_bridge_shm(create: bool, payload_bytes: usize, payload_out: &mut *mut c_void) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_maxalign(u64::from(create), payload_bytes as u64, payload_out, err) });
}
pub(crate) unsafe fn sift_pg_w4_scope_am_options<O>(rel: &HostRel, out: *mut O) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_scope_am_options(rel.as_ptr().cast(), out.cast(), err)
    })
}
#[inline]
pub(crate) unsafe fn sift_pg_scope_am_ref(
    st: *const CSiftScopeStorage,
    out: *mut CSiftManifestScopeRef,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *found_out = false;
        crate::scope::store::pg::pg_try_copy(|| {
            *found_out = crate::scope::store::am_rt::sift_scope_am_ref(st.cast(), out)
        })
    }
}
