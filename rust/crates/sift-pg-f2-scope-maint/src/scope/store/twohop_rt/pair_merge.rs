use super::super::impact_members::sift_f2s_selected_key;
use super::super::io_api::sift_f2s_member_add;
use super::super::route_reader::sift_rs_f2b_i64_in_sorted;
use super::super::spool::sift_scope_spool_free;
use super::*;
use crate::c::sift_host_check_interrupts;
use crate::f2::cube::abi::{SiftScopeMemberSpanC, SiftScopePairMapC};
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_key_of, sift_rs_f2a_spm_member_at,
    sift_rs_f2a_spm_ordinal_at,
};
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::CScopeKeyDecl;
use crate::scope::store::cow::api::{
    sift_scope_spool_new, sift_scope_spool_next, sift_scope_spool_put, sift_scope_spool_sort,
};
use crate::scope::store::pg::{
    SiftPgW5bProbeKeysArgs, SiftPgW5bScanPairsArgs, sift_pg_w4_index_close_nolock,
    sift_pg_w4_table_close_nolock, sift_pg_w5b_mem_init, sift_pg_w5b_probe_keys,
    sift_pg_w5b_scan_pairs,
};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_read_members(
    r_ptr: *mut CMemberRead,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
) {
    unsafe {
        Phase::ReadMembers.visit();
        let (r, spec_r) = (&mut *r_ptr, &*spec);
        let (rel, member, key, btree, ix) = super::open_rel_and_key_ix(heap, index, spec, false);
        let mut pairs = if !ix.is_null() || !spec_r.joined.is_null() || !r.map.is_null() {
            sift_scope_spool_new(r.mem.as_mut_ptr().cast(), SIFT_RUN_READ)
        } else {
            ptr::null_mut()
        };
        if !ix.is_null() {
            let mut vis = 0u64;
            pg_rs_call(index, |eb| {
                sift_pg_w5b_probe_keys(SiftPgW5bProbeKeysArgs {
                    rel: rel.cast(),
                    ix,
                    a_att: member,
                    b_att: key,
                    ma: r.map,
                    mb: km,
                    snap,
                    keys: r.keys,
                    nkeys: r.nkeys,
                    pairs,
                    filter: ptr::null(),
                    nfilter: 0,
                    reverse: false,
                    mem: r.mem.as_mut_ptr().cast(),
                    batch: false,
                    visits_out: &mut vis,
                    err: eb,
                })
            });
            sift_pg_w4_index_close_nolock(ix.cast());
        } else {
            pg_rs_call(index, |eb| {
                sift_pg_w5b_scan_pairs(SiftPgW5bScanPairsArgs {
                    btree,
                    rel: rel.cast(),
                    a_att: member,
                    ma: r.map,
                    b_att: key,
                    mb: km,
                    snap,
                    out: pairs,
                    read: r_ptr,
                    out_io: &mut pairs,
                    err: eb,
                })
            });
        }
        sift_pg_w4_table_close_nolock(rel.cast());
        if !spec_r.joined.is_null()
            && !probe_hops(ProbeHopsArgs {
                heap,
                index,
                spec,
                mm: r.map,
                km,
                snap,
                keys: r.keys,
                nkeys: r.nkeys,
                mem: r.mem.as_mut_ptr().cast(),
                pairs,
            })
        {
            scan_hops(ScanHopsArgs {
                heap,
                index,
                spec,
                mm: r.map,
                km,
                snap,
                mem: r.mem.as_mut_ptr().cast(),
                pairs,
                read: r_ptr,
                kind: SIFT_RUN_READ,
            });
        }
        if !pairs.is_null() {
            let (mut m, mut k) = (0i64, 0i64);
            sift_scope_spool_sort(pairs);
            while sift_scope_spool_next(&mut *pairs, &mut m, &mut k) {
                pg_rs_call(index, |eb| sift_host_check_interrupts(eb));
                let sel = sift_f2s_selected_key(r_ptr.cast(), k);
                if !sift_f2s_member_add(r_ptr.cast(), m, sel) {
                    break;
                }
            }
            sift_scope_spool_free(pairs);
        }
    }
}
pub(crate) unsafe fn sift_f2s_merge_pairs(
    base: *mut SiftScopePairMapC,
    edits: *const SiftScopePairMapC,
    ch: &CConnKeysFull,
    multiset: bool,
) -> *mut SiftScopePairMapC {
    unsafe {
        Phase::MergePairs.visit();
        let mut mem = [0u64; 14];
        pg_global::call(|eb| {
            sift_pg_w5b_mem_init(mem.as_mut_ptr().cast(), c"scope pairs".as_ptr(), 4, eb)
        });
        let pairs = sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_INDEXED);
        for pass in 0..2 {
            let pm: *const SiftScopePairMapC = if pass == 0 { base } else { edits };
            let nm = (*pm).nmembers;
            for i in 0..nm {
                let mut sp = SiftScopeMemberSpanC::default();
                pg_global::call(|eb| {
                    crate::try_status!(sift_host_check_interrupts(eb));
                    sift_rs_f2a_spm_member_at(&*pm, i, &mut sp, eb)
                });
                if pass == 0
                    && ch.n > 0
                    && sift_rs_f2b_i64_in_sorted(opt_slice(ch.keys, ch.n as usize), sp.id)
                {
                    continue;
                }
                for j in sp.first..sp.end {
                    let (mut ord, mut key) = (0u32, 0i64);
                    pg_global::call(|eb| {
                        crate::try_status!(sift_rs_f2a_spm_ordinal_at(&*pm, j, &mut ord, eb));
                        sift_rs_f2a_spm_key_of(pm, ord, &mut key, eb)
                    });
                    sift_scope_spool_put(pairs, sp.id, key);
                }
            }
        }
        {
            let mut eb = SiftErrBuf::default();
            let _ = sift_rs_f2a_spm_free(base, &mut eb);
            spool_map(
                c"scope pair merge map",
                pairs,
                mem.as_mut_ptr().cast(),
                multiset,
            )
        }
    }
}
