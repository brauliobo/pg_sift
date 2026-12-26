//! Split submodule of `ks_host`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use super::ks_host::{
    ks_op, ks_q, vs_false_2, vs_false_3, vs_false_5, vs_noop_3, vs_noop_6, vs_refuse_1,
    vs_refuse_4, vs_refuse_5, vs_refuse_6, vs_refuse_6i, vs_refuse_ibld,
};
use crate::flip7_core_root::extent::SiftExtent as CSiftExtent;
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, NO_LOCK, cm_op, cm_rel_info, sift_cpg_mcxt_current, sift_cpg_palloc,
    sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close, sift_cpg_table_open,
    sift_r3_raise_err_try,
};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_check_interrupts, sift_cpg_dir_free, sift_cpg_get_attname,
    sift_cpg_unlock_page,
};
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::ks_rel::{
    CKeystoreNeed, sift_rs_ks_ensure_all, sift_rs_ks_find, sift_rs_ks_finish_drops,
    sift_rs_ks_finish_layout, sift_rs_ks_follow_names, sift_rs_ks_follow_owner,
    sift_rs_ks_note_drop,
};
use crate::r3_f1_ct_ffi::ks_run::{
    CDICT_HEADER_U32S, CDictInfo, CDirSnapView, VRUN_HEAD_SIZE, sift_rs_ks_close,
    sift_rs_ks_find_code, sift_rs_ks_open_epoch, sift_rs_ks_refresh, sift_rs_ks_string,
    sift_rs_ks_word_codes,
};
use crate::r3_f1_ct_ffi::ks_run_write::sift_rs_ks_intern;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_tam_fns(fns: *mut *mut c_void) {
    let tbl: [*mut c_void; 14] = [
        vs_noop_6 as *mut c_void,
        vs_noop_3 as *mut c_void,
        vs_false_2 as *mut c_void,
        vs_false_5 as *mut c_void,
        vs_false_2 as *mut c_void,
        vs_false_3 as *mut c_void,
        vs_false_2 as *mut c_void,
        vs_false_5 as *mut c_void,
        vs_refuse_5 as *mut c_void,
        vs_refuse_6 as *mut c_void,
        vs_refuse_4 as *mut c_void,
        vs_refuse_6i as *mut c_void,
        vs_refuse_1 as *mut c_void,
        vs_refuse_ibld as *mut c_void,
    ];
    unsafe { ptr::copy_nonoverlapping(tbl.as_ptr(), fns, 14) };
}

pub(crate) unsafe fn ks_dep_scan(
    oid: u32,
    rev: bool,
    deptype: u8,
    zsub: bool,
    zrsub: bool,
    err: *mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let mut c = CpgCall::default()
        .i(0, 3)
        .u(0, oid as u64)
        .b(0, rev)
        .i(1, deptype as i64)
        .b(1, zsub)
        .b(2, zrsub);
    let st = unsafe { ks_op(16, &mut c, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok((c.p[0].cast(), c.i[2] as usize))
    }
}

pub(crate) unsafe fn ks_cat_act(
    act: i64,
    obj: u32,
    ref_obj: u32,
    deptype: u8,
    text: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 4)
        .i(1, act)
        .u(0, obj as u64)
        .u(1, ref_obj as u64)
        .i(2, deptype as i64)
        .p(0, text as *mut c_void);
    unsafe { ks_op(16, &mut c, err) }
}

pub(super) unsafe fn ks_heap_stores(
    heapoid: u32,
    err: *mut SiftErrBuf,
) -> Result<std::vec::Vec<u32>, SiftStatus> {
    let (arr, n) = unsafe { ks_dep_scan(heapoid, true, b'a', true, true, err) }?;
    let mut out = std::vec::Vec::new();
    for i in 0..n {
        let oid = unsafe { *arr.add(i) };
        if unsafe { sift_keystore_is_store(oid) } {
            out.push(oid);
        }
    }
    if !arr.is_null() {
        unsafe { sift_cpg_pfree(arr.cast()) };
    }
    Ok(out)
}

pub(super) unsafe fn ks_store_of_col(
    relid: u32,
    col: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !unsafe { sift_keystore_is_store(relid) } {
        return Ok(false);
    }
    let mut an = ptr::null_mut();
    let st = unsafe { sift_cpg_get_attname(relid, 1, &mut an, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let eq = !an.is_null()
        && unsafe {
            core::ffi::CStr::from_ptr(an).to_bytes() == core::ffi::CStr::from_ptr(col).to_bytes()
        };
    if !an.is_null() {
        unsafe { sift_cpg_pfree(an.cast()) };
    }
    Ok(eq)
}

pub(crate) unsafe fn ks_init_store(store: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut rel = ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(store, 8, &mut rel, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { sift_rs_ks_finish_layout(rel, err) };
    unsafe { sift_cpg_table_close(rel, NO_LOCK) };
    st
}

pub(super) fn ks_comment_cstr(col: *const c_char, tbl: *const c_char) -> std::ffi::CString {
    let cs = unsafe { core::ffi::CStr::from_ptr(col) }.to_string_lossy();
    let ts = unsafe { core::ffi::CStr::from_ptr(tbl) }.to_string_lossy();
    std::ffi::CString::new(std::format!(
        "Scope key store of column \"{cs}\" of table \"{ts}\", managed by sift: the distinct keys that the scope indexes that join by it name by a code. It holds keys only, no row ids or row data. Do not modify, truncate, rewrite or drop it: it goes with the last index that uses it, or with the table."
    ))
    .unwrap()
}

pub(crate) unsafe fn sift_ks_drop_unused_for_heap_try(
    heapoid: u32,
    cleaned_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *cleaned_out = false };
    let mut oc = CpgCall::default()
        .i(0, 15)
        .u(0, heapoid as u64)
        .i(1, ACCESS_SHARE_LOCK as i64);
    let st = unsafe { cm_op(12, &mut oc, err) };
    if st != SiftStatus::Ok || oc.p[1].is_null() {
        return st;
    }
    let heap = oc.p[1];
    let mut run_st = unsafe { ks_cat_act(4, heapoid, 0, 0, ptr::null(), err) };
    if run_st == SiftStatus::Ok {
        match unsafe { ks_heap_stores(heapoid, err) } {
            Ok(stores) => {
                for store in stores {
                    match unsafe { ks_dep_scan(store, true, b'n', false, false, err) } {
                        Ok((deps, nd)) => {
                            if !deps.is_null() {
                                unsafe { sift_cpg_pfree(deps.cast()) };
                            }
                            if nd == 0 {
                                run_st = unsafe { ks_cat_act(0, store, 0, 0, ptr::null(), err) };
                                if run_st != SiftStatus::Ok {
                                    break;
                                }
                            }
                        }
                        Err(s) => {
                            run_st = s;
                            break;
                        }
                    }
                }
            }
            Err(s) => run_st = s,
        }
    }
    unsafe { sift_cpg_table_close(heap, NO_LOCK) };
    if run_st == SiftStatus::Ok {
        unsafe { *cleaned_out = true };
    }
    run_st
}

pub(crate) unsafe fn sift_ks_ensure_one_try(
    heap: *mut c_void,
    index: *mut c_void,
    attno: i16,
    pending_store_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *pending_store_out = 0 };
    let hoid = unsafe { sift_cpg_rel_oid(heap) };
    let mut col = ptr::null_mut();
    let st = unsafe { sift_cpg_get_attname(hoid, attno, &mut col, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let st = unsafe { ks_cat_act(4, hoid, 0, 0, ptr::null(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut store = 0u32;
    let st = unsafe { sift_ks_find_try(hoid, attno, &mut store, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut cq = CpgCall::default();
    cq.u[0] = hoid as u64;
    unsafe { ks_q(11, &mut cq) };
    let hnsp = cq.u[2] as u32;
    if store == 0 {
        let mut pass = 0i64;
        loop {
            let mut nc = CpgCall::default()
                .i(0, 8)
                .p(0, heap)
                .p(1, col.cast())
                .i(1, pass)
                .u(1, hnsp as u64);
            let st = unsafe { ks_op(16, &mut nc, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let cand = nc.u[0] as u32;
            if cand == 0 {
                break;
            }
            match unsafe { ks_store_of_col(cand, col, err) } {
                Ok(true) => {
                    store = cand;
                    break;
                }
                Ok(false) => pass += 1,
                Err(s) => return s,
            }
        }
        if store != 0 {
            let st = unsafe { ks_cat_act(1, store, hoid, b'a', ptr::null(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { ks_cat_act(5, 0, 0, 0, ptr::null(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = unsafe { ks_init_store(store, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    if store == 0 {
        let mut mc = CpgCall::default().p(0, heap).p(1, col.cast()).p(2, index);
        let st = unsafe { ks_op(18, &mut mc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        store = mc.u[0] as u32;
        let st = unsafe { ks_cat_act(1, store, hoid, b'a', ptr::null(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let comm = ks_comment_cstr(col, unsafe { sift_cpg_rel_name(heap) });
        let st = unsafe { ks_cat_act(6, store, 0, 0, comm.as_ptr(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        if mc.b[0] {
            unsafe { *pending_store_out = store };
        } else {
            let st = unsafe { ks_init_store(store, err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    let ioid = unsafe { sift_cpg_rel_oid(index) };
    let (deps, nd) = match unsafe { ks_dep_scan(ioid, false, b'n', false, false, err) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    let mut has_dep = false;
    for i in 0..nd {
        if unsafe { *deps.add(i) } == store {
            has_dep = true;
            break;
        }
    }
    if !deps.is_null() {
        unsafe { sift_cpg_pfree(deps.cast()) };
    }
    if !has_dep {
        let st = unsafe { ks_cat_act(1, ioid, store, b'n', ptr::null(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = unsafe { ks_cat_act(5, 0, 0, 0, ptr::null(), err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    #[cfg(feature = "testing")]
    {
        let mut wc = CpgCall::default();
        let st = unsafe { ks_op(22, &mut wc, err) };
        if st != SiftStatus::Ok {
            return st;
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_ks_init_store_if_exists_try(
    store: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cq = CpgCall::default();
    cq.u[0] = store as u64;
    unsafe { ks_q(11, &mut cq) };
    if cq.b[0] {
        unsafe { ks_init_store(store, err) }
    } else {
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_ks_follow_owner_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut cq = CpgCall::default();
    cq.u[0] = heapoid as u64;
    unsafe { ks_q(11, &mut cq) };
    if !cq.b[0] {
        return SiftStatus::Ok;
    }
    let owner = cq.u[1] as u32;
    let stores = match unsafe { ks_heap_stores(heapoid, err) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    for store in stores {
        let mut sq = CpgCall::default();
        sq.u[0] = store as u64;
        unsafe { ks_q(11, &mut sq) };
        if sq.b[0] && sq.u[1] as u32 != owner {
            let st = unsafe { ks_cat_act(3, store, owner, 0, ptr::null(), err) };
            if st != SiftStatus::Ok {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_ks_follow_names_try(heapoid: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut oc = CpgCall::default()
        .i(0, 15)
        .u(0, heapoid as u64)
        .i(1, ACCESS_SHARE_LOCK as i64);
    let st = unsafe { cm_op(12, &mut oc, err) };
    if st != SiftStatus::Ok || oc.p[1].is_null() {
        return st;
    }
    let heap = oc.p[1];
    let mut hq = CpgCall::default();
    hq.u[0] = heapoid as u64;
    unsafe { ks_q(11, &mut hq) };
    let nsp = hq.u[2] as u32;
    let mut run_st = SiftStatus::Ok;
    match unsafe { ks_heap_stores(heapoid, err) } {
        Ok(stores) => {
            for store in stores {
                let mut sq = CpgCall::default();
                sq.u[0] = store as u64;
                unsafe { ks_q(11, &mut sq) };
                let was = sq.u[2] as u32;
                let mut col = ptr::null_mut();
                run_st = unsafe { sift_cpg_get_attname(store, 1, &mut col, err) };
                if run_st != SiftStatus::Ok {
                    break;
                }
                let mut cur_name = ptr::null_mut();
                run_st = unsafe {
                    crate::r3_col_ffi::am_host_a::sift_r3_lock_rel_name_try(
                        store,
                        &mut cur_name,
                        err,
                    )
                };
                if run_st != SiftStatus::Ok {
                    break;
                }
                let mut target: *mut c_char = ptr::null_mut();
                let mut pass = 0i64;
                loop {
                    let mut nc = CpgCall::default()
                        .i(0, 8)
                        .p(0, heap)
                        .p(1, col.cast())
                        .i(1, pass)
                        .u(1, nsp as u64);
                    run_st = unsafe { ks_op(16, &mut nc, err) };
                    if run_st != SiftStatus::Ok {
                        break;
                    }
                    let cand: *mut c_char = nc.p[2].cast();
                    if unsafe {
                        crate::r3_f1_ct_ffi::ks_run::sift_rs_ks_name_matches(
                            was, nsp, cand, cur_name,
                        )
                    } {
                        break;
                    }
                    if nc.u[0] == 0 {
                        target = cand;
                        break;
                    }
                    pass += 1;
                }
                if run_st != SiftStatus::Ok {
                    break;
                }
                if target.is_null() {
                    continue;
                }
                let mut rc = CpgCall::default()
                    .i(0, 9)
                    .u(0, store as u64)
                    .u(1, was as u64)
                    .u(2, nsp as u64);
                rc.p[0] = if unsafe {
                    core::ffi::CStr::from_ptr(target).to_bytes()
                        != core::ffi::CStr::from_ptr(cur_name).to_bytes()
                } {
                    target.cast()
                } else {
                    ptr::null_mut()
                };
                run_st = unsafe { ks_op(16, &mut rc, err) };
                if run_st != SiftStatus::Ok {
                    break;
                }
                let comm = ks_comment_cstr(col, unsafe { sift_cpg_rel_name(heap) });
                run_st = unsafe { ks_cat_act(6, store, 0, 0, comm.as_ptr(), err) };
                if run_st != SiftStatus::Ok {
                    break;
                }
            }
        }
        Err(s) => run_st = s,
    }
    unsafe { sift_cpg_table_close(heap, ACCESS_SHARE_LOCK) };
    run_st
}

pub(crate) unsafe fn sift_ks_find_try(
    heapoid: u32,
    attno: i16,
    out_oid: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out_oid = 0 };
    let mut col = ptr::null_mut();
    let st = unsafe { sift_cpg_get_attname(heapoid, attno, &mut col, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let stores = match unsafe { ks_heap_stores(heapoid, err) } {
        Ok(v) => v,
        Err(s) => return s,
    };
    for store in stores {
        match unsafe { ks_store_of_col(store, col, err) } {
            Ok(true) => {
                unsafe { *out_oid = store };
                break;
            }
            Ok(false) => {}
            Err(s) => return s,
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_ks_rel_finish_layout_try(
    rel: *mut c_void,
    meta_flag: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().i(0, 5).p(0, rel).u(0, meta_flag as u64);
    unsafe { ks_op(16, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_collect_all_drop_heaps_try(
    heaps_out: *mut *mut u32,
    n_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    let st = unsafe { ks_op(21, &mut c, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let stores = c.p[0].cast::<u32>();
    let nstores = c.i[0] as usize;
    let mut heaps = std::vec::Vec::<u32>::new();
    for i in 0..nstores {
        let sid = unsafe { *stores.add(i) };
        let (hs, nh) = match unsafe { ks_dep_scan(sid, false, b'a', false, false, err) } {
            Ok(v) => v,
            Err(st) => {
                if !stores.is_null() {
                    unsafe { sift_cpg_pfree(stores.cast()) };
                }
                return st;
            }
        };
        if nh > 0 && unsafe { *hs } != 0 {
            heaps.push(unsafe { *hs });
        }
        if !hs.is_null() {
            unsafe { sift_cpg_pfree(hs.cast()) };
        }
    }
    if !stores.is_null() {
        unsafe { sift_cpg_pfree(stores.cast()) };
    }
    if heaps.is_empty() {
        unsafe {
            *heaps_out = ptr::null_mut();
            *n_out = 0;
        }
        return SiftStatus::Ok;
    }
    let mut arr = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            heaps.len() * core::mem::size_of::<u32>(),
            false,
            &mut arr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        ptr::copy_nonoverlapping(heaps.as_ptr(), arr.cast::<u32>(), heaps.len());
        *heaps_out = arr.cast();
        *n_out = heaps.len();
    }
    SiftStatus::Ok
}

// ---- Public C-caller trampolines (previously in col_ks.c) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_is_store(relid: u32) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = relid as u64;
    unsafe { ks_q(11, &mut c) };
    c.b[0] && c.b[1]
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_open(store: u32, lock: c_int) -> *mut c_void {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |out, eb| {
            sift_rs_ks_open_epoch(store, lock, 0, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_close(ks: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_close(ks, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_refresh(ks: *mut c_void) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_refresh(ks, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_string(
    ks: *mut c_void,
    code: u32,
    len: *mut u32,
) -> *const c_char {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |out, eb| {
            sift_rs_ks_string(ks, code, len, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_find_code(
    ks: *mut c_void,
    s: *const c_char,
    len: u32,
) -> i64 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), -1, |out, eb| {
            sift_rs_ks_find_code(ks, s, len, out, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_word_codes(
    ks: *mut c_void,
    words: *const i64,
    nwords: u32,
    out_ptr: *mut *mut i64,
    nout: *mut u32,
    cap: *mut u32,
    all_matched: *mut bool,
    limit: u32,
) -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_ks_word_codes(
                ks,
                words,
                nwords,
                out_ptr,
                nout,
                cap,
                all_matched,
                limit,
                out,
                eb,
            )
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_intern(
    ks: *mut c_void,
    batch: *const c_void,
    pol: *const c_void,
    map: *mut u32,
) -> u32 {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), 0, |out, eb| {
            sift_rs_ks_intern(ks, batch, pol, map, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_find(heap: *mut c_void, attno: i16) -> u32 {
    unsafe {
        pg_rs_call_out(heap, 0, |out, eb| {
            sift_rs_ks_find(sift_cpg_rel_oid(heap), attno, out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_finish_layout(rel: *mut c_void) {
    unsafe { pg_rs_call(rel, |eb| sift_rs_ks_finish_layout(rel, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_need(
    needs: *mut c_void,
    heap: *mut c_void,
    attno: i16,
) -> *mut c_void {
    unsafe {
        pg_rs_call_out(heap, ptr::null_mut(), |out, eb| {
            let mut p = ptr::null_mut();
            let st = sift_cpg_palloc(
                sift_cpg_mcxt_current(),
                core::mem::size_of::<CKeystoreNeed>(),
                false,
                &mut p,
                eb,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            *p.cast::<CKeystoreNeed>() = CKeystoreNeed {
                heap,
                relid: sift_cpg_rel_oid(heap),
                attno,
                _pad: 0,
            };
            let mut c = CpgCall::default().i(0, 6).p(0, needs).p(1, p);
            let st = ks_op(16, &mut c, eb);
            if st == SiftStatus::Ok {
                *out = c.p[2];
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_ensure_all(needs: *mut c_void, index: *mut c_void) {
    unsafe {
        pg_rs_call(index, |eb| {
            let mut c = CpgCall::default().i(0, 7).p(0, needs);
            let st = ks_op(16, &mut c, eb);
            if st != SiftStatus::Ok {
                return st;
            }
            let len = c.i[1] as usize;
            let arr = c.p[1].cast::<CKeystoreNeed>();
            if len == 0 {
                return SiftStatus::Ok;
            }
            let st = sift_rs_ks_ensure_all(arr, len, index, eb);
            sift_cpg_pfree(arr.cast());
            st
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_note_drop(heapoid: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_note_drop(heapoid, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_finish_drops() -> bool {
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |out, eb| {
            sift_rs_ks_finish_drops(out, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_follow_owner(heapoid: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_follow_owner(heapoid, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_keystore_follow_names(heapoid: u32) {
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_follow_names(heapoid, eb)) };
}
