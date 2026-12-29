use super::mem_replace::sift_f2s_mem_map;
#[cfg(feature = "testing")]
use super::pg_leaf::debug1_str;
use super::slot_abi::sift_pg_w5a_mcxt_alloc_huge;
use super::spool::{
    ScopeSpool, sift_rs_f2b_spool_join_via, sift_rs_f2b_spool_remap_codes, sift_scope_spool_free,
    sift_scope_spool_rows, sift_scope_spool_spilled,
};
use super::storage_api::sift_f2s_pair_pages;
use super::structs::CScopeParts;
use super::v3_rt::sift_pg_pairs_multiset;
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_spm_build;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::{CScopeCfgFull, CScopeKeyDecl};
use crate::scope::store::cow::api::{
    sift_scope_spool_new, sift_scope_spool_next, sift_scope_spool_sort,
};
use crate::scope::store::pg::{
    sift_pg_w4_index_close_nolock, sift_pg_w4_table_close_nolock, sift_pg_w5b_check_pair_types,
    sift_pg_w5b_hop_index, sift_pg_w5b_journal_probe, sift_pg_w5b_key_index,
    sift_pg_w5b_keymap_collect_begin, sift_pg_w5b_keymap_collect_end, sift_pg_w5b_mem_init,
    sift_pg_w5b_probe_keys, sift_pg_w5b_probe_via, sift_pg_w5b_rel_index, sift_pg_w5b_scan_pairs,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_OID;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
mod pair_merge;
pub use self::pair_merge::*;
pub(super) const SIFT_RUN_READ: i32 = 0;
pub(super) const SIFT_RUN_READ_INDEXED: i32 = 1;
pub(super) const SIFT_RUN_BUILD: i32 = 2;
pub(super) const SIFT_RUN_INDEXED: i32 = 3;
#[repr(C)]
#[derive(Debug)]
pub struct CMemberRead {
    pub mem: [u8; 112],
    pub _pad0: [u8; 8],
    pub keys: *const i64,
    pub nkeys: u32,
    pub _pad1: [u8; 36],
    pub map: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    pub _tail: [u8; 16],
}
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CConnKeysFull {
    pub keys: *mut i64,
    pub kept: *mut u8,
    pub _pad0: u64,
    pub n: u32,
    pub _tail: [u8; 12],
}
const _: () = {
    assert!(size_of::<CMemberRead>() == 192);
    assert!(size_of::<CConnKeysFull>() == 40);
};
use crate::host::sift_mem_end;
#[inline]
pub(super) unsafe fn sift_pg_w5b_mem_end(mem: *mut sift_pg_base::abi::engine::CMemTracker) {
    unsafe { sift_mem_end(mem) };
}
use crate::host::{
    sift_scope_hop_journal as sift_pg_w5b_hop_journal,
    sift_scope_journal_index as sift_pg_w5b_journal_index,
};
pub(crate) fn sift_f2s_join_via_step(emit_keys: bool) {
    (if emit_keys {
        Phase::EmitKeys
    } else {
        Phase::NextGroup
    })
    .visit();
}
pub(crate) fn sift_f2s_pairs_array(n: u64, width: usize) -> *mut c_void {
    let mut out = ptr::null_mut();
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                sift_pg_w5a_mcxt_alloc_huge((n.max(1) as usize) * width, &mut out),
            )
        })
    };
    out
}
pub(super) unsafe fn join_via(groups: *mut ScopeSpool, hop: *mut ScopeSpool, out: *mut ScopeSpool) {
    unsafe {
        Phase::JoinVia.visit();
        pg_global::result(|| sift_rs_f2b_spool_join_via(groups, hop, out));
    }
}
#[cfg(feature = "testing")]
unsafe fn map_bytes(pm: *mut SiftScopePairMapC) -> usize {
    use super::pair_pages_rt::CPairProbe;
    use super::pg_leaf::sift_pg_mcxt_allocated;
    use crate::scope::store::delta::rt::sift_pg_mcxt_of;
    use sift_pg_agg_abi::externs::GetMemoryChunkSpace;
    unsafe {
        let map = &*pm;
        let held = if map.probe.is_null() {
            GetMemoryChunkSpace(map.member_ids.cast())
                + GetMemoryChunkSpace(map.scope_keys.cast())
                + GetMemoryChunkSpace(map.offsets.cast())
                + GetMemoryChunkSpace(map.key_ordinals.cast())
        } else {
            let probe = &*map.probe.cast::<CPairProbe>();
            sift_pg_mcxt_allocated(sift_pg_mcxt_of(probe.arg)) as usize
        };
        held + GetMemoryChunkSpace(pm.cast())
    }
}
pub(super) unsafe fn spool_map(
    _scope: &'static core::ffi::CStr,
    pairs: *mut ScopeSpool,
    mem: *mut sift_pg_base::abi::engine::CMemTracker,
    multiset: bool,
) -> *mut SiftScopePairMapC {
    unsafe {
        let pm = if sift_scope_spool_spilled(&*pairs) {
            let keys = sift_scope_spool_sort(pairs);
            sift_f2s_pair_pages(pairs.cast(), keys.cast(), multiset).cast()
        } else {
            let mut n = 0u32;
            let rows = sift_scope_spool_rows(&*pairs, &mut n);
            sift_spm_build(rows.cast(), u64::from(n), multiset)
        };
        {
            #[cfg(feature = "testing")]
            let budget = (*mem).budget;
            sift_scope_spool_free(pairs);
            sift_pg_w5b_mem_end(mem);
            #[cfg(feature = "testing")]
            crate::scope::common::note_memory(_scope, budget, map_bytes(pm));
        }
        pm
    }
}
pub(super) unsafe fn scan_hops(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    mem: *mut u8,
    pairs: *mut ScopeSpool,
    read: *mut CMemberRead,
    kind: i32,
) {
    unsafe {
        let groups = sift_scope_spool_new(mem, kind);
        let hop = sift_scope_spool_new(mem, kind);
        let (mut joined, mut via) = (ptr::null_mut(), ptr::null_mut());
        let (g1, k1, b1, g2, m2, b2) = open_two_hops(heap, index, spec, &mut joined, &mut via);
        pg_rs_call(index, |eb| {
            let mut dummy = groups;
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_scan_pairs(
                    b1,
                    joined,
                    g1,
                    ptr::null_mut(),
                    k1,
                    km,
                    snap,
                    groups,
                    read,
                    &mut dummy
                )
            ));
            let mut dummy2 = hop;
            crate::status_of(
                eb,
                sift_pg_w5b_scan_pairs(
                    b2,
                    via,
                    g2,
                    ptr::null_mut(),
                    m2,
                    mm,
                    snap,
                    hop,
                    ptr::null_mut(),
                    &mut dummy2,
                ),
            )
        });
        join_via(groups, hop, pairs);
        sift_scope_spool_free(groups);
        sift_scope_spool_free(hop);
        sift_pg_w4_table_close_nolock(via);
        sift_pg_w4_table_close_nolock(joined);
    }
}
pub(crate) unsafe fn sift_f2s_load_pairs(
    heap: *mut HostRel,
    index: *mut HostRel,
    sc_ptr: *const CScopeCfgFull,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    intern: bool,
) -> *mut SiftScopePairMapC {
    unsafe {
        let sc = &*sc_ptr;
        let (spec, mut rel) = (sc.spec, ptr::null_mut());
        let (mut m0, mut k0, mut b0) = (0i16, 0i16, 0u32);
        let mut mem = [0u64; 14];
        let mm = sift_f2s_mem_map(sc.mem.cast());
        let multiset = sift_pg_pairs_multiset(index.cast(), spec.cast());
        let coded = intern && (!mm.is_null() || !km.is_null());
        let run_kind = if !intern {
            SIFT_RUN_READ_INDEXED
        } else if coded {
            SIFT_RUN_BUILD
        } else {
            SIFT_RUN_INDEXED
        };
        pg_rs_call(index, |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_rel_index(heap, index, spec, &mut rel, &mut m0, &mut k0, &mut b0)
            ));
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_check_pair_types(rel, m0, k0, (*spec).key_name)
            ));
            crate::status_of(
                eb,
                sift_pg_w5b_mem_init(
                    mem.as_mut_ptr().cast(),
                    c"scope pairs".as_ptr(),
                    if intern { 4 } else { 1 },
                ),
            )
        });
        let mut pairs = sift_scope_spool_new(mem.as_mut_ptr().cast(), run_kind);
        {
            if intern && !mm.is_null() {
                pg_rs_call(index, |eb| {
                    crate::status_of(eb, sift_pg_w5b_keymap_collect_begin(&mut *mm))
                });
            }
            if intern && !km.is_null() {
                pg_rs_call(index, |eb| {
                    crate::status_of(eb, sift_pg_w5b_keymap_collect_begin(&mut *km))
                });
            }
            let mut out_p = pairs;
            pg_rs_call(index, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_scan_pairs(
                        b0,
                        rel,
                        m0,
                        mm,
                        k0,
                        km,
                        snap,
                        pairs,
                        ptr::null_mut(),
                        &mut out_p,
                    ),
                )
            });
            let spec_r = &*spec;
            if !spec_r.joined.is_null() {
                scan_hops(
                    heap,
                    index,
                    spec,
                    mm,
                    km,
                    snap,
                    mem.as_mut_ptr().cast(),
                    pairs,
                    ptr::null_mut(),
                    if intern {
                        SIFT_RUN_BUILD
                    } else {
                        SIFT_RUN_READ
                    },
                );
            }
            let (mut mc, mut kc) = (ptr::null_mut::<u32>(), ptr::null_mut::<u32>());
            if intern && !mm.is_null() {
                pg_rs_call(index, |eb| {
                    crate::status_of(eb, sift_pg_w5b_keymap_collect_end(mm, &mut mc))
                });
            }
            if intern && !km.is_null() {
                pg_rs_call(index, |eb| {
                    crate::status_of(eb, sift_pg_w5b_keymap_collect_end(km, &mut kc))
                });
            }
            sift_pg_w4_table_close_nolock(rel);
            if coded {
                crate::pg_result(index, || {
                    sift_rs_f2b_spool_remap_codes(&mut pairs, mem.as_mut_ptr().cast(), mc, kc)
                });
            }
            sift_pg_base::guard::free_opt(mc);
            sift_pg_base::guard::free_opt(kc);
            spool_map(c"scope pair map", pairs, mem.as_mut_ptr().cast(), multiset)
        }
    }
}
pub(super) unsafe fn probe_hops(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    mem: *mut u8,
    pairs: *mut ScopeSpool,
) -> bool {
    unsafe {
        let (mut joined, mut via, mut jix, mut vix) = (
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let (g1, k1, b1, g2, m2, b2) = open_two_hops(heap, index, spec, &mut joined, &mut via);
        pg_rs_call(index, |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_key_index(joined, b1, k1, g1, &mut jix)
            ));
            crate::status_of(eb, sift_pg_w5b_key_index(via, b2, g2, m2, &mut vix))
        });
        let probed = !jix.is_null() && !vix.is_null();
        if probed {
            let groups = sift_scope_spool_new(mem, SIFT_RUN_READ);
            let mut vis = 0u64;
            pg_rs_call(index, |eb| {
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_w5b_probe_keys(
                        joined,
                        jix,
                        g1,
                        k1,
                        ptr::null_mut(),
                        km,
                        snap,
                        keys,
                        nkeys,
                        groups,
                        ptr::null(),
                        0,
                        false,
                        mem,
                        false,
                        &mut vis
                    )
                ));
                crate::status_of(
                    eb,
                    sift_pg_w5b_probe_via(
                        via.cast(),
                        vix,
                        g2,
                        m2,
                        mm,
                        snap,
                        groups,
                        pairs,
                        ptr::null(),
                        0,
                        false,
                        &mut vis,
                    ),
                )
            });
            sift_scope_spool_free(groups);
        }
        if !jix.is_null() {
            sift_pg_w4_index_close_nolock(jix.cast());
        }
        if !vix.is_null() {
            sift_pg_w4_index_close_nolock(vix.cast());
        }
        sift_pg_w4_table_close_nolock(via);
        sift_pg_w4_table_close_nolock(joined);
        probed
    }
}
pub(crate) unsafe fn sift_f2s_probe_pairs(
    heap: *mut HostRel,
    index: *mut HostRel,
    sc_ptr: *const CScopeCfgFull,
    snap: *mut sift_abi::HostSnap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    keys: *const i64,
    nkeys: u32,
) -> *mut SiftScopePairMapC {
    unsafe {
        if nkeys == 0 {
            return ptr::null_mut();
        }
        let sc = &*sc_ptr;
        let spec = sc.spec;
        let (rel, member, key, _btree, ix) = open_rel_and_key_ix(heap, index, spec, true);
        if ix.is_null() {
            sift_pg_w4_table_close_nolock(rel.cast());
            return ptr::null_mut();
        }
        let mut mem = [0u64; 14];
        let mm = sift_f2s_mem_map(sc.mem.cast());
        let mut vis = 0u64;
        pg_rs_call(index, |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_mem_init(mem.as_mut_ptr().cast(), c"scope pairs".as_ptr(), 1),
            )
        });
        let pairs = sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_READ_INDEXED);
        pg_rs_call(index, |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_probe_keys(
                    rel.cast(),
                    ix,
                    member,
                    key,
                    mm,
                    km,
                    snap,
                    keys,
                    nkeys,
                    pairs,
                    ptr::null(),
                    0,
                    false,
                    mem.as_mut_ptr().cast(),
                    false,
                    &mut vis,
                ),
            )
        });
        sift_pg_w4_index_close_nolock(ix.cast());
        sift_pg_w4_table_close_nolock(rel.cast());
        let spec_r = &*spec;
        let probed = spec_r.joined.is_null()
            || probe_hops(
                heap,
                index,
                spec,
                mm,
                km,
                snap,
                keys,
                nkeys,
                mem.as_mut_ptr().cast(),
                pairs,
            );
        if !probed {
            sift_scope_spool_free(pairs);
            sift_pg_w5b_mem_end(mem.as_mut_ptr().cast());
            return ptr::null_mut();
        }
        spool_map(
            c"scope pair map",
            pairs,
            mem.as_mut_ptr().cast(),
            sift_pg_pairs_multiset(index.cast(), spec.cast()),
        )
    }
}
pub(crate) unsafe fn sift_f2s_probe_edited(p_ptr: *mut CScopeParts) -> *mut SiftScopePairMapC {
    unsafe {
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let spec = sc.spec;
        let spec_r = &*spec;
        let owner = if !sc.owner.is_null() {
            sc.owner
        } else {
            p.rel.cast()
        };
        let multiset = sift_pg_pairs_multiset(owner, spec.cast());
        let mm = sift_f2s_mem_map(sc.mem.cast());
        let kf = if p.nfkeys > 0 { p.fkeys } else { ptr::null() };
        let mut direct = ptr::null_mut();
        let (mut member, mut key, mut b0) = (0i16, 0i16, 0u32);
        let mut mem = [0u64; 14];
        pg_rs_call(owner.cast(), |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_rel_index(
                    p.heap,
                    owner.cast(),
                    spec,
                    &mut direct,
                    &mut member,
                    &mut key,
                    &mut b0
                )
            ));
            crate::status_of(
                eb,
                sift_pg_w5b_mem_init(mem.as_mut_ptr().cast(), c"scope pair edits".as_ptr(), 1),
            )
        });
        let pairs = sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_READ_INDEXED);
        let report = |_map: *mut SiftScopePairMapC, _visits: u64| {
            #[cfg(feature = "testing")]
            debug1_str(&format!(
                "scope pair edit probe: changed={} visits={_visits} pairs={} multiset={} coded={}",
                p.npair_changed,
                (*_map).npairs,
                u8::from(multiset),
                u8::from(!mm.is_null())
            ));
        };
        let (mut visits, mut ix) = (0u64, ptr::null_mut());
        pg_rs_call(owner.cast(), |eb| {
            crate::status_of(eb, sift_pg_w5b_key_index(direct, b0, member, key, &mut ix))
        });
        let mut ok = false;
        if !ix.is_null() {
            let mut v = 0u64;
            pg_rs_call(owner.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5b_probe_keys(
                        direct,
                        ix,
                        key,
                        member,
                        p.km,
                        mm,
                        p.snap,
                        p.pair_changed,
                        p.npair_changed,
                        pairs,
                        kf,
                        p.nfkeys,
                        true,
                        ptr::null_mut(),
                        true,
                        &mut v,
                    ),
                )
            });
            sift_pg_w4_index_close_nolock(ix.cast());
            visits += v;
            ok = true;
        } else if p.nfkeys > 0 {
            let mut v = 0u64;
            if probe_key_index_once(
                owner,
                direct,
                b0,
                key,
                member,
                mm,
                p.km,
                p.snap,
                p.fkeys,
                p.nfkeys,
                pairs,
                p.pair_changed,
                p.npair_changed,
                false,
                &mut v,
            ) {
                visits += v;
                ok = true;
            }
        }
        if !ok {
            let journal = if !spec_r.joined.is_null() {
                sift_pg_w5b_hop_journal(direct.cast(), 0, member, key, b0)
            } else {
                sift_pg_w5b_journal_index(direct.cast(), member, key, b0)
            };
            if journal != INVALID_OID {
                let mut v = 0u64;
                pg_rs_call(owner.cast(), |eb| {
                    crate::status_of(
                        eb,
                        sift_pg_w5b_journal_probe(
                            direct,
                            journal,
                            b0,
                            member,
                            key,
                            member,
                            mm,
                            p.km,
                            p.snap,
                            p.pair_changed,
                            p.npair_changed,
                            kf,
                            p.nfkeys,
                            false,
                            pairs,
                            &mut v,
                        ),
                    )
                });
                visits += v;
                ok = true;
            }
        }
        sift_pg_w4_table_close_nolock(direct);
        if !ok {
            sift_scope_spool_free(pairs);
            sift_pg_w5b_mem_end(mem.as_mut_ptr().cast());
            return ptr::null_mut();
        }
        if spec_r.joined.is_null() {
            let map = spool_map(
                c"scope pair edit map",
                pairs,
                mem.as_mut_ptr().cast(),
                multiset,
            );
            report(map, visits);
            return map;
        }
        let (mut joined, mut via, mut jix) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let (mut g1, mut k1, mut g2, mut m2) = (0i16, 0i16, 0i16, 0i16);
        let (mut b1, mut b2) = (0u32, 0u32);
        pg_rs_call(owner.cast(), |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_hop_index(
                    p.heap,
                    owner.cast(),
                    spec,
                    1,
                    &mut joined,
                    &mut g1,
                    &mut k1,
                    &mut b1
                )
            ));
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_hop_index(
                    p.heap,
                    owner.cast(),
                    spec,
                    2,
                    &mut via,
                    &mut g2,
                    &mut m2,
                    &mut b2
                )
            ));
            crate::status_of(eb, sift_pg_w5b_key_index(joined, b1, g1, k1, &mut jix))
        });
        let jjournal = if jix.is_null() {
            sift_pg_w5b_hop_journal(joined.cast(), 1, g1, k1, b1)
        } else {
            INVALID_OID
        };
        let groups = sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_READ);
        let mut gok = false;
        if !jix.is_null() || jjournal != INVALID_OID {
            let mut v = 0u64;
            if probe_key_index_once(
                owner,
                via,
                b2,
                m2,
                g2,
                ptr::null_mut(),
                mm,
                p.snap,
                p.pair_changed,
                p.npair_changed,
                groups,
                ptr::null(),
                0,
                true,
                &mut v,
            ) {
                gok = true;
            } else {
                let vj = sift_pg_w5b_hop_journal(via.cast(), 2, g2, m2, b2);
                if vj != INVALID_OID {
                    pg_rs_call(owner.cast(), |eb| {
                        crate::status_of(
                            eb,
                            sift_pg_w5b_journal_probe(
                                via,
                                vj,
                                b2,
                                g2,
                                m2,
                                m2,
                                ptr::null_mut(),
                                mm,
                                p.snap,
                                p.pair_changed,
                                p.npair_changed,
                                ptr::null(),
                                0,
                                false,
                                groups,
                                &mut v,
                            ),
                        )
                    });
                    gok = true;
                }
            }
            visits += v;
        }
        let map = if gok {
            let mut v = 0u64;
            if !jix.is_null() {
                pg_rs_call(owner.cast(), |eb| {
                    crate::status_of(
                        eb,
                        sift_pg_w5b_probe_via(
                            joined.cast(),
                            jix,
                            g1,
                            k1,
                            p.km,
                            p.snap,
                            groups,
                            pairs,
                            kf,
                            p.nfkeys,
                            true,
                            &mut v,
                        ),
                    )
                });
            } else {
                let gkeys = sift_scope_spool_new(mem.as_mut_ptr().cast(), SIFT_RUN_READ);
                let mut gids: Vec<i64> = Vec::new();
                let (mut g, mut m) = (0i64, 0i64);
                sift_scope_spool_sort(groups);
                while sift_scope_spool_next(&mut *groups, &mut g, &mut m) {
                    if gids.last() != Some(&g) {
                        gids.push(g);
                    }
                }
                if !gids.is_empty() {
                    pg_rs_call(owner.cast(), |eb| {
                        crate::status_of(
                            eb,
                            sift_pg_w5b_journal_probe(
                                joined,
                                jjournal,
                                b1,
                                g1,
                                k1,
                                g1,
                                ptr::null_mut(),
                                p.km,
                                p.snap,
                                gids.as_ptr(),
                                gids.len() as u32,
                                kf,
                                p.nfkeys,
                                false,
                                gkeys,
                                &mut v,
                            ),
                        )
                    });
                    join_via(gkeys, groups, pairs);
                }
                sift_scope_spool_free(gkeys);
            }
            {
                sift_scope_spool_free(groups);
                let map = spool_map(
                    c"scope pair edit map",
                    pairs,
                    mem.as_mut_ptr().cast(),
                    multiset,
                );
                report(map, visits + v);
                map
            }
        } else {
            sift_scope_spool_free(groups);
            sift_scope_spool_free(pairs);
            sift_pg_w5b_mem_end(mem.as_mut_ptr().cast());
            ptr::null_mut()
        };
        if !jix.is_null() {
            sift_pg_w4_index_close_nolock(jix.cast());
        }
        sift_pg_w4_table_close_nolock(via);
        sift_pg_w4_table_close_nolock(joined);
        map
    }
}
unsafe fn open_two_hops(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    joined: &mut *mut HostRel,
    via: &mut *mut HostRel,
) -> (i16, i16, u32, i16, i16, u32) {
    let (mut g1, mut k1, mut g2, mut m2) = (0i16, 0i16, 0i16, 0i16);
    let (mut b1, mut b2) = (0u32, 0u32);
    unsafe {
        pg_rs_call(index, |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_hop_index(heap, index, spec, 1, joined, &mut g1, &mut k1, &mut b1)
            ));
            crate::status_of(
                eb,
                sift_pg_w5b_hop_index(heap, index, spec, 2, via, &mut g2, &mut m2, &mut b2),
            )
        });
    }
    (g1, k1, b1, g2, m2, b2)
}
pub(super) unsafe fn open_rel_and_key_ix(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    check_types: bool,
) -> (*mut c_void, i16, i16, u32, *mut c_void) {
    let (mut rel, mut ix) = (ptr::null_mut(), ptr::null_mut());
    let (mut member, mut key, mut btree) = (0i16, 0i16, 0u32);
    unsafe {
        pg_rs_call(index, |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5b_rel_index(
                    heap,
                    index,
                    spec,
                    &mut rel,
                    &mut member,
                    &mut key,
                    &mut btree
                )
            ));
            if check_types {
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_w5b_check_pair_types(rel, member, key, (*spec).key_name)
                ));
            }
            crate::status_of(eb, sift_pg_w5b_key_index(rel, btree, key, member, &mut ix))
        });
    }
    (rel.cast(), member, key, btree, ix)
}
unsafe fn probe_key_index_once(
    owner: *mut c_void,
    rel: *mut HostRel,
    btree: u32,
    key_att: i16,
    mem_att: i16,
    mm: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    snap: *mut sift_abi::HostSnap,
    keys: *const i64,
    nkeys: u32,
    spool: *mut ScopeSpool,
    skip_keys: *const i64,
    nskip: u32,
    dedup_out: bool,
    visits: &mut u64,
) -> bool {
    unsafe {
        let mut ix = ptr::null_mut();
        pg_rs_call(owner.cast(), |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_key_index(rel, btree, key_att, mem_att, &mut ix),
            )
        });
        if ix.is_null() {
            return false;
        }
        pg_rs_call(owner.cast(), |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_probe_keys(
                    rel,
                    ix,
                    mem_att,
                    key_att,
                    mm,
                    km,
                    snap,
                    keys,
                    nkeys,
                    spool,
                    skip_keys,
                    nskip,
                    false,
                    ptr::null_mut(),
                    dedup_out,
                    visits,
                ),
            )
        });
        sift_pg_w4_index_close_nolock(ix.cast());
        true
    }
}

sift_pg_base::from_zeros!(CConnKeysFull);
