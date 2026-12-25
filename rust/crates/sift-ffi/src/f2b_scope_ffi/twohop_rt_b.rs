//! Pure-Rust scope pair loading, two-hop B-tree/journal probing, member
//! reading, and pair merging runtime (replaces 100% of `src/col/f2/scope/twohop.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
    sift_pg_phase_visit_w5b, sift_pg_w4_index_close_nolock, sift_pg_w4_table_close_nolock,
    sift_pg_w5b_check_pair_types, sift_pg_w5b_hop_index, sift_pg_w5b_journal_probe,
    sift_pg_w5b_key_index, sift_pg_w5b_keymap_collect_begin, sift_pg_w5b_keymap_collect_end,
    sift_pg_w5b_mem_init, sift_pg_w5b_probe_keys, sift_pg_w5b_probe_via, sift_pg_w5b_rel_index,
    sift_pg_w5b_scan_pairs,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_OID;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::f2a_cube_ffi::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at,
    sift_rs_f2a_spm_ordinal_at, sift_spm_build,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::cfg_structs::{CScopeCfgFull, CScopeSpec};
use super::super::impact_members::sift_f2s_selected_key;
use super::super::mem_replace::sift_f2s_mem_map;
use super::super::pg_leaf::sift_pg_debug1;
use super::super::route_reader_ffi::sift_rs_f2b_i64_in_sorted;
use super::super::scope_cow_api::{
    sift_scope_spool_new, sift_scope_spool_next, sift_scope_spool_put, sift_scope_spool_sort,
};
use super::super::scope_io_api::sift_f2s_member_add;
use super::super::scope_storage_api::sift_f2s_pair_pages;
use super::super::scope_structs::CScopeParts;
use super::super::spool::{
    ScopeSpool, sift_rs_f2b_spool_join_via, sift_rs_f2b_spool_remap_codes, sift_scope_spool_free,
    sift_scope_spool_rows, sift_scope_spool_spilled,
};
use super::super::v3_rt::sift_pg_pairs_multiset;
use super::super::w5a_structs::sift_pg_w5a_mcxt_alloc_huge;

#[allow(unused_imports)]
use super::*;

/// Replaces `sift_f2s_read_members` (`src/col/f2/scope/twohop.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_read_members(
    r_ptr: *mut CMemberRead,
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CScopeSpec,
    snap: *mut c_void,
    km: *mut c_void,
) {
    unsafe { sift_pg_phase_visit_w5b(5) };
    let r = unsafe { &mut *r_ptr };
    let spec_r = unsafe { &*spec.cast::<super::super::scope_structs::CScopeSpec>() };
    let (mut rel, mut ix) = (ptr::null_mut(), ptr::null_mut());
    let (mut member, mut key, mut btree) = (0i16, 0i16, 0u32);
    unsafe {
        pg_rs_call(index, |eb| {
            let s1 = sift_pg_w5b_rel_index(
                heap,
                index,
                spec,
                &mut rel,
                &mut member,
                &mut key,
                &mut btree,
                eb,
            );
            if s1 != SiftStatus::Ok {
                return s1;
            }
            sift_pg_w5b_key_index(rel, btree, key, member, &mut ix, eb)
        });
    }
    let mut pairs = if !ix.is_null() || !spec_r.joined.is_null() || !r.map.is_null() {
        unsafe { sift_scope_spool_new(r.mem.as_mut_ptr().cast(), SIFT_RUN_READ) }
    } else {
        ptr::null_mut()
    };
    if !ix.is_null() {
        let mut vis = 0u64;
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w5b_probe_keys(
                    rel,
                    ix,
                    member,
                    key,
                    r.map,
                    km,
                    snap,
                    r.keys,
                    r.nkeys,
                    pairs,
                    ptr::null(),
                    0,
                    false,
                    r.mem.as_mut_ptr().cast(),
                    false,
                    &mut vis,
                    eb,
                )
            });
            sift_pg_w4_index_close_nolock(ix);
        }
    } else {
        unsafe {
            pg_rs_call(index, |eb| {
                sift_pg_w5b_scan_pairs(
                    btree, rel, member, r.map, key, km, snap, pairs, r_ptr, &mut pairs, eb,
                )
            });
        }
    }
    unsafe { sift_pg_w4_table_close_nolock(rel) };
    if !spec_r.joined.is_null()
        && !unsafe {
            probe_hops(
                heap,
                index,
                spec,
                r.map,
                km,
                snap,
                r.keys,
                r.nkeys,
                r.mem.as_mut_ptr().cast(),
                pairs,
            )
        }
    {
        unsafe {
            scan_hops(
                heap,
                index,
                spec,
                r.map,
                km,
                snap,
                r.mem.as_mut_ptr().cast(),
                pairs,
                r_ptr,
                SIFT_RUN_READ,
            )
        };
    }
    if !pairs.is_null() {
        let (mut m, mut k) = (0i64, 0i64);
        unsafe { sift_scope_spool_sort(pairs) };
        while unsafe { sift_scope_spool_next(pairs, &mut m, &mut k) } {
            unsafe {
                pg_rs_call(index, |eb| sift_host_check_interrupts(eb));
                let sel = sift_f2s_selected_key(r_ptr.cast(), k);
                if !sift_f2s_member_add(r_ptr.cast(), m, sel) {
                    break;
                }
            }
        }
        unsafe { sift_scope_spool_free(pairs) };
    }
}

/// Replaces `sift_f2s_merge_pairs` (`src/col/f2/scope/twohop.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_merge_pairs(
    base: *mut SiftScopePairMapC,
    edits: *const SiftScopePairMapC,
    changed: *const CConnKeysFull,
    multiset: bool,
) -> *mut SiftScopePairMapC {
    unsafe { sift_pg_phase_visit_w5b(6) };
    let mut mem = [0u64; 14];
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_w5b_mem_init(mem.as_mut_ptr().cast(), c"scope pairs".as_ptr(), 4, eb)
        })
    };
    let pairs = unsafe { sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_INDEXED) };
    let ch = unsafe { &*changed };
    for pass in 0..2 {
        let pm: *const SiftScopePairMapC = if pass == 0 { base } else { edits };
        let nm = unsafe { (*pm).nmembers };
        for i in 0..nm {
            let mut sp: SiftScopeMemberSpanC = unsafe { core::mem::zeroed() };
            unsafe {
                pg_rs_call(ptr::null_mut(), |eb| {
                    let rs = sift_host_check_interrupts(eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    sift_rs_f2a_spm_member_at(pm, i, &mut sp, eb)
                });
            }
            if pass == 0 && ch.n > 0 && unsafe { sift_rs_f2b_i64_in_sorted(ch.keys, ch.n, sp.id) } {
                continue;
            }
            for j in sp.first..sp.end {
                let (mut ord, mut key) = (0u32, 0i64);
                unsafe {
                    pg_rs_call(ptr::null_mut(), |eb| {
                        let rs = sift_rs_f2a_spm_ordinal_at(pm, j, &mut ord, eb);
                        if rs != SiftStatus::Ok {
                            return rs;
                        }
                        sift_rs_f2a_spm_key_of(pm, ord, &mut key, eb)
                    });
                    sift_scope_spool_put(pairs, sp.id, key);
                }
            }
        }
    }
    unsafe {
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_rs_f2a_spm_free(base, &mut eb);
        spool_map(pairs, mem.as_mut_ptr().cast(), multiset)
    }
}
