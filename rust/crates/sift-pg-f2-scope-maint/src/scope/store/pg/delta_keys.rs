use crate::scope::store::abi::CExtVec;
use crate::scope::store::cfg::structs::{CF2Store, CRowBuf};
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::pg::part_manifest::*;
use crate::scope::store::slot_abi::CChainStamp;
use crate::scope::store::structs::CScopeParts;
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::{CSiftExtent, CSiftGranuleDesc};
use sift_abi::{HostRel, SiftStatus};
pub(crate) unsafe fn sift_pg_w5a_cdi_snapshot_map(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    part: *mut sift_pg_col::host::types::CSiftPart,
    xc: *mut c_void,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        match unsafe {
            {
                let mut result_p6 = core::ptr::null_mut();
                crate::check_status(
                    crate::scope::store::pg::storage::sift_f2s_pg_cdi_snapshot_map(
                        rel,
                        e.cast_mut().cast(),
                        tail.cast_mut().cast(),
                        part,
                        xc.cast(),
                        version,
                        &raw mut result_p6,
                        err,
                    ),
                )
                .map(|()| result_p6)
            }
        } {
            Ok(a) => {
                unsafe { *out = a.cast() };
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn sift_pg_w5a_cdi_read_tids(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    dir: *const CSiftGranuleDesc,
    g: u32,
    gm: *const c_void,
    out: &mut *mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_cdi_read_tids(rel, part, dir.cast(), g, gm.cast())
        })
    })
}
pub(crate) unsafe fn sift_pg_replace_delta_open(
    p: *mut CScopeParts,
    k: i32,
    part: *mut sift_pg_col::host::types::CSiftPart,
    mt: *mut sift_pg_base::abi::engine::CMemTracker,
    rdr_buf: *mut c_void,
    map_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p4 = core::ptr::null_mut();
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_open(
                i64::from(k),
                p.cast(),
                part,
                mt.cast(),
                rdr_buf.cast(),
                &raw mut a_p4,
                err,
            );
            *map_out = a_p4;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_replace_delta_next(
    rdr_buf: *mut c_void,
    gm_out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_next(
                rdr_buf.cast(),
                &raw mut a_p1,
                err,
            );
            *gm_out = a_p1;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_w5a_l0_slab_stamp(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    out: *mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let st = crate::host::sift_l0_slab_stamp(rel, part_id, head);
            ptr::copy_nonoverlapping(
                (&raw const st).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CChainStamp>(),
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_l0_slab_read(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    rb: *mut CRowBuf,
    store: *const CF2Store,
    snap: *mut sift_abi::HostSnap,
    href_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *href_out = crate::host::sift_l0_slab_read(
                rel,
                part_id,
                head,
                rb.cast(),
                (&raw const (*store).spec).cast(),
                snap,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })
    })
}
pub(crate) unsafe fn sift_pg_w5a_rowbuf_new(
    store: *const CF2Store,
    out: &mut *mut CRowBuf,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = crate::host::sift_rowbuf_new((&raw const (*store).spec))
        })
    })
}
pub(crate) unsafe fn sift_pg_keystore_open_refresh(
    oid: u32,
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_keystore_open(
                u64::from(oid),
                &raw mut a_p0,
                err,
            );
            *out = a_p0.cast();
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_keystore_close(s: *mut c_void) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_keystore_close(s.cast(), err)
    })
}
pub(crate) unsafe fn sift_pg_mem_bytes_raw(
    map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    store: *mut sift_abi::handles::SiftF2Store,
    code: i64,
    len: &mut u32,
    ptr_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p2 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_keymap_bytes(
                code,
                map,
                store.cast(),
                &raw mut a_p2,
                &raw mut a_u1,
                err,
            )
        };

        *ptr_out = a_p2.cast();
        *len = a_u1 as u32;

        st
    })
}
pub(crate) unsafe fn sift_pg_keymap_bytes(
    map: *const sift_pg_base::abi::engine::CSiftKeyMap,
    code: i64,
    len: &mut u32,
    ptr_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *ptr_out = crate::host::sift_keymap_bytes(map.cast_mut(), code, len)
        })
    })
}
pub(crate) unsafe fn sift_pg_mem_code_lookup_raw(
    map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    store: *mut sift_abi::handles::SiftF2Store,
    s: *const c_char,
    len: u32,
    code: &mut i64,
    found: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_i0: i64 = 0;
        let mut a_u2: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_keystore_find_code(
                map,
                store.cast(),
                s.cast_mut().cast(),
                u64::from(len),
                &raw mut a_i0,
                &raw mut a_u2,
                err,
            )
        };

        *code = a_i0;
        *found = a_u2 != 0;

        st
    })
}
pub(crate) unsafe fn sift_pg_keystore_word_codes(
    st_p: *mut c_void,
    w: *const i64,
    nw: u32,
    m: *mut *mut i64,
    n: *mut u32,
    cap: *mut u32,
    mt: *mut bool,
    lim: u32,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u3: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_keystore_word_codes(
                st_p.cast(),
                w.cast_mut().cast(),
                m.cast(),
                n,
                cap,
                mt,
                u64::from(nw),
                u64::from(lim),
                &raw mut a_u3,
                err,
            )
        };
        *ok = a_u3 != 0;
        st
    })
}
pub(crate) unsafe fn sift_pg_mem_open_rel(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    write: bool,
    map: *mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
    oid: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { super::pg_open_keymap_rel(12, heap, index, spec, false, write, map, oid) }
}
pub(crate) unsafe fn sift_pg_w5b_keymap_collect_begin(
    km: &mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_keymap_collect_begin(km);
        })
    })
}
pub(crate) unsafe fn sift_pg_w5b_keymap_collect_end(
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    codes_out: &mut *mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *codes_out = crate::host::sift_keymap_collect_end(km, true)
        })
    })
}
pub(crate) unsafe fn sift_pg_w4_cdict_create(
    cx: *mut sift_abi::HostMemCtx,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || *out = crate::host::sift_cdict_create(cx).cast())
    })
}
pub(crate) unsafe fn sift_pg_cdict_intern(
    seen: *mut c_void,
    s: *const c_char,
    len: u32,
    code_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u2: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_cdict_intern(
                seen.cast(),
                s.cast_mut().cast(),
                u64::from(len),
                &raw mut a_u2,
                err,
            )
        };
        unsafe { sift_pg_base::guard::write_opt(code_out, a_u2 as u32) };
        st
    })
}
pub(crate) unsafe fn sift_pg_part_dict_code(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    key_leaf: i32,
    key: *const c_char,
    code_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut dict = ptr::null();
        *code_out = -1;
        let st = unsafe {
            crate::status_of(err, sift_pg_part_dict_load(rel, part, key_leaf, &mut dict))
        };
        if st == SiftStatus::Ok && !dict.is_null() {
            unsafe {
                let d = &*dict;
                *code_out =
                    crate::scope::store::map_rows::sift_scope_dict_code(d.n, d.off, d.bytes, key);
            }
        }
        st
    })
}
pub(crate) unsafe fn sift_pg_scope_key_datum(
    typ: u32,
    map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    id: i64,
    datum_out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u2: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_scope_key_datum(
                id,
                map,
                u64::from(typ),
                &raw mut a_u2,
                err,
            )
        };
        unsafe { *datum_out = a_u2 as usize };
        st
    })
}
pub(crate) unsafe fn sift_pg_w6a_ext_vec_add(
    vec: *mut CExtVec,
    start: u32,
    nblocks: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        host_try_copy(err, || {
            let e = CSiftExtent { start, nblocks };
            sift_pg_core::sys::root::extent::sift_ext_vec_add(vec.cast(), (&raw const e).cast());
        })
    })
}
/* ---- Par / DSA / Barrier / LZ4 / Mpost ---- */
pub(crate) unsafe fn sift_pg_par_pool_run(
    nthreads: i32,
    loop_fn: unsafe extern "C" fn(i32, *mut c_void),
    stop_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_par_pool_start(
            i64::from(nthreads),
            core::ptr::with_exposed_provenance_mut(loop_fn as usize),
            core::ptr::with_exposed_provenance_mut(stop_fn as usize),
            arg,
            err,
        )
    })
}
pub(crate) unsafe fn sift_pg_dsa_alloc_copy(
    dsa: *mut sift_abi::PgDsaArea,
    src: *const u8,
    len: usize,
    dp_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u2: u64 = 0;
        unsafe {
            let st = crate::scope::store::pg::storage::sift_f2s_pg_dsa_allocate(
                dsa,
                src.cast_mut().cast(),
                len as u64,
                &raw mut a_u2,
                err,
            );
            *dp_out = a_u2;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_dsa_free_ptr(
    dsa: *mut sift_abi::PgDsaArea,
    dp: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        crate::scope::store::pg::storage::sift_f2s_pg_dsa_free(dsa, dp, err)
    })
}
pub(crate) unsafe fn sift_pg_par_barrier_step(
    mem: *mut u8,
    op: i32,
    npart: i32,
    bar: *mut c_void,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u1: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_par_barrier_await(
                i64::from(op),
                i64::from(npart),
                mem.cast(),
                bar.cast(),
                &raw mut a_u1,
                err,
            )
        };
        unsafe { sift_pg_base::guard::write_opt(ok_out, a_u1 != 0) };
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_par_enter(
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st =
            unsafe { crate::scope::store::pg::storage::sift_f2s_pg_par_enter(&raw mut a_p0, err) };
        *out = a_p0.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_par_setup(
    ldr: *mut c_void,
    nworkers: i32,
    sh_sz: usize,
    parts_sz: usize,
    snap: *mut sift_abi::HostSnap,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_u3: u64 = 0;
        let st = unsafe {
            crate::scope::store::pg::storage::sift_f2s_pg_register_snapshot_w6b_par_setup(
                i64::from(nworkers),
                ldr.cast(),
                snap,
                sh_sz as u64,
                parts_sz as u64,
                &raw mut a_u3,
                err,
            )
        };
        *ok_out = a_u3 != 0;
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_par_launch(
    ldr: *mut c_void,
    label: *const c_char,
    idx: *mut HostRel,
    nworkers: i32,
    phase: *mut c_void,
    launched_out: &mut i32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        match unsafe {
            {
                let mut result_i1: i64 = 0;
                let mut result_u1: u64 = 0;
                crate::check_status(crate::scope::store::pg::storage::sift_f2s_pg_par_launch(
                    i64::from(nworkers),
                    ldr.cast(),
                    label.cast_mut().cast(),
                    idx,
                    phase.cast(),
                    &raw mut result_i1,
                    &raw mut result_u1,
                    err,
                ))
                .map(|()| (result_i1, result_u1))
            }
        } {
            Ok(a) => {
                *ok_out = a.1 != 0;
                *launched_out = a.0 as i32;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) unsafe fn sift_pg_w6b_lz4w_init(
    w: *mut c_void,
    f: *mut sift_abi::HostBufFile,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::scope::store::cow::api::sift_lz4w_init(w, f, cx);
        })
    })
}
pub(crate) unsafe fn sift_pg_w6b_lz4w_finish(
    w: *mut c_void,
    len_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *len_out = crate::scope::store::cow::api::sift_lz4w_finish(w)
        })
    })
}
pub(crate) unsafe fn sift_pg_w6b_lz4r_open(
    r: *mut c_void,
    f: *mut c_void,
    disk_len: u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::scope::store::cow::api::sift_lz4r_open(r, f.cast(), disk_len);
        })
    })
}
pub(crate) unsafe fn sift_pg_mpost_build_layout(
    part_id: u64,
    np: *const c_void,
    pids: *const u64,
    nparts: u32,
    gen_hash_out: &mut u64,
    base_out: &mut u32,
    ngran_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mut pl: crate::f2::cube::abi::SiftMpostLayoutC = core::mem::zeroed();
            crate::f2::cube::mpost::sift_mpost_build_layout(
                part_id,
                np.cast(),
                pids,
                nparts,
                &mut pl,
            );
            *gen_hash_out = pl.gen_hash;
            *base_out = if pl.nspans > 0 && !pl.spans.is_null() {
                (*pl.spans).global_base
            } else {
                0
            };
            *ngran_out = pl.ngranules;
            if !pl.spans.is_null() {
                crate::c::sift_host_free(pl.spans);
            }
        })
    })
}
pub(crate) unsafe fn sift_pg_fuse_par_merge_plan<J>(
    job: *const J,
    npart: i32,
    plan_out: *mut c_void,
    active_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *active_out = false;
        host_try_copy(err, || {
            *active_out = crate::f2::cube::api_build::sift_scope_par_merge_plan(
                job.cast(),
                npart,
                plan_out.cast(),
            )
        })
    })
}
pub(crate) unsafe fn sift_pg_fuse_par_merge_worker<J>(
    job: *const J,
    plan: *mut sift_abi::handles::Plan,
    sfs: *mut sift_abi::PgSharedFileSet,
    pfx: *const c_char,
    scx: *mut sift_abi::HostMemCtx,
    mem_budget: u64,
    pk_io: &mut u64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut mem: crate::scope::store::abi::CMemTracker = core::mem::zeroed();
        crate::try_status!(crate::scope::store::pg::access::sift_f2s_pg_mem_init_sub(
            (&raw mut mem).cast(),
            c"scope_fused_par_merge".as_ptr().cast_mut().cast(),
            scx,
            mem_budget,
            err,
        ));
        let st2 = host_try_copy(err, || {
            crate::f2::cube::api_build::sift_scope_par_merge_worker(
                job.cast(),
                plan.cast(),
                sfs,
                pfx,
                ptr::null_mut(),
            );
        });
        let mut ma_u1: u64 = 0;
        let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_used_fuse_par_merge_worker(
            (&raw mut mem).cast(),
            &raw mut ma_u1,
            err,
        );
        *pk_io = (*pk_io).max(ma_u1);
        let _ = crate::scope::store::pg::access::sift_f2s_pg_mem_end((&raw mut mem).cast(), err);
        st2
    })
}
