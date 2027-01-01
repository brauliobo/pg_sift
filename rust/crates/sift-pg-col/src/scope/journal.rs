pub(super) use crate::abi::consts::ACCESS_SHARE_LOCK;
use crate::abi::consts::SIFT_CONN_NO_JOURNAL;
pub(super) use crate::abi::consts::SIFT_CONN_OK;
use crate::abi::consts::{SIFT_CONN_OVERFLOW, SIFT_SCOPE_MAX};
pub(super) use crate::common::SIFT_SCOPE_JOURNALS;
use crate::host::f2::{sift_rs_f2b_journal_merge_two_path, sift_rs_f2b_journal_order_start};
use crate::host::types::SiftConnTagsC;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftKeyMap;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
pub use sift_col_api::journal_records::SiftConnStampC;
pub type ScopeStamps = [SiftConnStampC; SIFT_SCOPE_JOURNALS];
use sift_col_api::journal_records::{
    GROUPS_MEMO_GROUPS, GROUPS_MEMO_KEYS, GROUPS_MEMO_N, GroupsMemoEntry, JOURNAL_MEMO_N,
};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
/// C-ABI mirror of `SiftConnKeys` (`src/col/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnKeysC {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftColJournalOps {
    pub accepts_auto_key: bool,
    pub ready: Option<unsafe extern "C" fn(*mut HostRel, *mut HostRel) -> bool>,
    pub on: unsafe extern "C" fn(*mut HostRel) -> bool,
    pub take: unsafe extern "C" fn(*mut HostRel, *mut HostRel, *mut HostSnap, *mut SiftConnStampC) -> c_int,
    pub vouches: unsafe extern "C" fn(*mut HostRel, *mut HostRel, *const SiftConnStampC, *mut HostSnap) -> c_int,
    pub inserted_rows: unsafe extern "C" fn(*mut HostRel, *mut HostRel, *const SiftConnStampC) -> u64,
    pub changed: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *const SiftConnStampC,
        *mut HostSnap,
        u32,
        bool,
        *mut SiftConnKeysC,
    ) -> c_int,
    pub unchanged:
        Option<unsafe extern "C" fn(*mut HostRel, *mut HostRel, *const SiftConnStampC, *mut HostSnap) -> bool>,
    pub state: unsafe extern "C" fn(*mut HostRel, *mut u64, *mut u64) -> bool,
    pub alter: unsafe extern "C" fn(*mut HostRel, *mut HostRel),
    pub fill: unsafe extern "C" fn(*mut HostRel, *mut sift_abi::HostCallInfo) -> usize,
}
impl Default for SiftConnKeysC {
    fn default() -> Self {
        Self { keys: ptr::null_mut(), kept: ptr::null_mut(), added: ptr::null_mut(), n: 0, cap: 0, nkept: 0 }
    }
}
#[derive(Copy, Clone, Default)]
struct JournalMemoEntry {
    index: u32,
    scope: c_int,
    gen_val: u64,
    n: usize,
    rel: [u32; SIFT_SCOPE_JOURNALS],
    jidx: [u32; SIFT_SCOPE_JOURNALS],
    via_btree: u32,
    via: i16,
    member: i16,
    skey: [i16; SIFT_SCOPE_JOURNALS],
}
struct ScopeJournalGlobals {
    j_memo: [JournalMemoEntry; JOURNAL_MEMO_N],
    j_slot: u32,
    g_memo: Vec<GroupsMemoEntry>,
    g_slot: u32,
    g_registered: bool,
    fail_at: c_int,
    steps: c_int,
}
impl ScopeJournalGlobals {
    fn new() -> Self {
        Self {
            j_memo: [JournalMemoEntry::default(); JOURNAL_MEMO_N],
            j_slot: 0,
            g_memo: vec![GroupsMemoEntry::default(); GROUPS_MEMO_N],
            g_slot: 0,
            g_registered: false,
            fail_at: 0,
            steps: 0,
        }
    }
}
sift_pg_base::pg_backend_local! {
static SJ: RefCell<ScopeJournalGlobals> = RefCell::new(ScopeJournalGlobals::new());
}
pub(super) struct ScopeJournals {
    index: *mut HostRel,
    scope: c_int,
    pub(super) n: usize,
    pub(super) rel: [*mut c_void; SIFT_SCOPE_JOURNALS],
    pub(super) jidx: [*mut c_void; SIFT_SCOPE_JOURNALS],
    via_btree: u32,
    via: i16,
    member: i16,
    skey: [i16; SIFT_SCOPE_JOURNALS],
}
impl ScopeJournals {
    pub(super) fn empty(index: *mut HostRel, scope: c_int) -> Self {
        Self {
            index,
            scope,
            n: 0,
            rel: [ptr::null_mut(); SIFT_SCOPE_JOURNALS],
            jidx: [ptr::null_mut(); SIFT_SCOPE_JOURNALS],
            via_btree: 0,
            via: 0,
            member: 0,
            skey: [0; SIFT_SCOPE_JOURNALS],
        }
    }
    pub(super) fn close(&mut self) -> Result<(), SiftError> {
        while self.n > 0 {
            self.n -= 1;
            unsafe {
                crate::pg_prim::sift_cpg_index_close(self.jidx[self.n].cast(), 0);
                crate::pg_prim::sift_cpg_table_close(self.rel[self.n].cast(), 0);
            }
        }
        Ok(())
    }
    fn add(&mut self, rel: *mut HostRel, joid: u32, lock: i64) -> Result<(), SiftError> {
        journal_step()?;
        let c_index: *mut HostRel = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            crate::pg_prim::sift_cpg_index_open(joid, lock as i32, output, eb)
        })?;
        self.jidx[self.n] = c_index.cast();
        self.rel[self.n] = rel.cast();
        self.n += 1;
        Ok(())
    }
}
fn journal_step() -> Result<(), SiftError> {
    let hit = SJ.with(|s| {
        let mut g = s.borrow_mut();
        if g.fail_at > 0 {
            g.steps += 1;
            if g.steps == g.fail_at {
                return Some(g.steps);
            }
        }
        None
    });
    if let Some(steps) = hit {
        unsafe { super::host_b2::step_err(i64::from(steps)) }?;
    }
    Ok(())
}
pub(super) fn catmemo_begin(which: i32) -> Result<u64, SiftError> {
    sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::ffi::sift_sc_memo_begin(which, output, eb)
    })
}
pub(super) fn journals_open(
    index: &HostRel,
    scope: c_int,
    lock: i64,
    j_out: &mut ScopeJournals,
) -> Result<bool, SiftError> {
    *j_out = ScopeJournals::empty(index.as_ptr(), scope);
    let (c_count, c_paths, _, c_fact) = unsafe { super::host_b2::specs_info(index, i64::from(scope)) }?;
    let nscopes = c_count as c_int;
    let njournals = c_paths as usize;
    let fact_oid = c_fact as u32;
    if nscopes == 0 || scope < 0 || scope >= nscopes {
        return Ok(false);
    }
    let idx_oid = index.oid();
    let gen_val = catmemo_begin(0)?;
    let memo_hit = SJ.with(|s| {
        s.borrow().j_memo.iter().copied().find(|m| m.index == idx_oid && m.scope == scope && m.gen_val == gen_val)
    });
    if let Some(m) = memo_hit {
        super::host_b2::memo_hit();
        j_out.via_btree = m.via_btree;
        j_out.via = m.via;
        j_out.member = m.member;
        for j in 0..m.n {
            journal_step()?;
            j_out.skey[j] = m.skey[j];
            let tc_relation: *mut HostRel = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                crate::pg_prim::sift_cpg_table_open(m.rel[j], ACCESS_SHARE_LOCK, output, eb)
            })?;
            j_out.add(tc_relation, m.jidx[j], lock)?;
        }
        return Ok(true);
    }
    let hc_relation: *mut HostRel = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        crate::pg_prim::sift_cpg_table_open(fact_oid, ACCESS_SHARE_LOCK, output, eb)
    })?;
    let heap = hc_relation;
    let loop_res = (|| -> Result<bool, SiftError> {
        for j in 0..njournals {
            journal_step()?;
            let rc = unsafe {
                super::host_b2::resolve_hop(&*heap.cast::<sift_abi::HostRel>(), index, i64::from(scope), j as i64)
            }?;
            let rel = rc.relation;
            let btree = rc.btree as u32;
            let joid = rc.journal as u32;
            let a = rc.member as i16;
            let b = rc.key as i16;
            if joid == 0 {
                if !rel.is_null() {
                    unsafe { crate::pg_prim::sift_cpg_table_close(rel.cast(), 0) };
                }
                j_out.close()?;
                return Ok(false);
            }
            j_out.skey[j] = if j == 2 { a } else { b };
            if j == 2 {
                j_out.via_btree = btree;
                j_out.via = a;
                j_out.member = b;
            }
            j_out.add(rel.cast(), joid, lock)?;
        }
        Ok(true)
    })();
    unsafe { crate::pg_prim::sift_cpg_table_close(heap, 0) };
    let opened = loop_res?;
    if !opened {
        return Ok(false);
    }
    if unsafe { super::ffi::sift_sc_memo_valid(0, gen_val) } {
        let mut entry = JournalMemoEntry {
            index: idx_oid,
            scope,
            gen_val,
            n: j_out.n,
            rel: [0; SIFT_SCOPE_JOURNALS],
            jidx: [0; SIFT_SCOPE_JOURNALS],
            via_btree: j_out.via_btree,
            via: j_out.via,
            member: j_out.member,
            skey: j_out.skey,
        };
        for j in 0..j_out.n {
            entry.rel[j] = unsafe { (*j_out.rel[j].cast::<sift_abi::HostRel>()).oid() };
            entry.jidx[j] = unsafe { (*j_out.jidx[j].cast::<sift_abi::HostRel>()).oid() };
        }
        SJ.with(|s| {
            let mut g = s.borrow_mut();
            let slot = crate::datum_cache::memo_slot(&mut g.j_slot, JOURNAL_MEMO_N, c"journal_memo_ring");
            g.j_memo[slot] = entry;
        });
    }
    Ok(true)
}
/* ---- Groups memo cache callbacks ---- */
pub extern "C" fn sift_rs_sj_groups_oldest() -> u64 {
    SJ.with(|s| s.borrow().g_memo.iter().filter(|m| !m.groups.is_empty()).map(|m| m.used).min().unwrap_or(u64::MAX))
}
pub extern "C" fn sift_rs_sj_groups_evict_one() -> bool {
    SJ.with(|s| {
        let mut g = s.borrow_mut();
        let victim = g
            .g_memo
            .iter()
            .enumerate()
            .filter(|(_, m)| !m.groups.is_empty())
            .min_by_key(|(_, m)| m.used)
            .map(|(i, _)| i);
        if let Some(i) = victim {
            g.g_memo[i] = GroupsMemoEntry::default();
            true
        } else {
            false
        }
    })
}
pub extern "C" fn sift_rs_sj_groups_evict_all() {
    SJ.with(|s| {
        for m in &mut s.borrow_mut().g_memo {
            *m = GroupsMemoEntry::default();
        }
    });
}
struct GroupTagsCtx<'a> {
    j: &'a ScopeJournals,
    snap: &'a HostSnap,
    keys: &'a [i64],
    km: Option<&'a SiftKeyMap>,
    stamp: &'a SiftConnStampC,
    changed: &'a [i64],
}
fn groups_memo_usable(g: &GroupTagsCtx<'_>) -> bool {
    !unsafe { crate::ks::sift_ks_top_xid_valid() }
        && g.keys.len() <= GROUPS_MEMO_KEYS
        && (g.km.is_none() || g.keys.iter().all(|&key| key >= 0))
}
pub unsafe extern "C" fn sift_rs_sj_groups_fill(
    tags: *mut c_void,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let g = &*arg.cast::<GroupTagsCtx<'_>>();
            let gen_val = catmemo_begin(1)?;
            let idx_oid = (*g.j.index).oid();
            let stamp = *g.stamp;
            let usable = groups_memo_usable(g);
            let add = |keys: &[i64]| crate::host::f1::sift_conn_tags_add(tags.cast(), keys.as_ptr(), keys.len() as u32);
            let cached: Option<Vec<i64>> = if usable {
                let tick = crate::host::sys::sift_cache_tick();
                SJ.with(|s| {
                    let mut st = s.borrow_mut();
                    for m in &mut st.g_memo {
                        if !m.groups.is_empty()
                            && m.index == idx_oid
                            && m.scope == g.j.scope
                            && m.gen_val == gen_val
                            && m.lineage == stamp.lineage
                            && m.xmin == stamp.xmin
                            && m.keys == g.keys
                        {
                            m.used = tick;
                            return Some(m.groups.clone());
                        }
                    }
                    None
                })
            } else {
                None
            };
            if let Some(groups) = cached {
                super::host_b2::memo_hit();
                add(&groups);
            } else {
                let mut fc_groups: *mut i64 = Default::default();
                let fc_ngroups: u32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                    super::ffi::sift_sc_groups(
                        g.j.index,
                        g.j.scope,
                        g.km.map_or(ptr::null_mut(), SiftKeyMap::as_ptr),
                        g.snap.as_ptr(),
                        g.keys.as_ptr(),
                        g.keys.len() as u32,
                        &mut fc_groups,
                        output,
                        eb,
                    )
                })?;
                let now_ptr = fc_groups;
                let now_n = fc_ngroups as usize;
                let current = sift_pg_base::guard::opt_slice(now_ptr, now_n);
                add(current);
                if usable && super::ffi::sift_sc_memo_valid(1, gen_val) && now_n + g.changed.len() <= GROUPS_MEMO_GROUPS
                {
                    let need_reg = SJ.with(|s| {
                        let mut st = s.borrow_mut();
                        let r = !st.g_registered;
                        st.g_registered = true;
                        r
                    });
                    if need_reg {
                        super::ffi::sift_sc_register_groups();
                    }
                    let mut all = Vec::with_capacity(now_n + g.changed.len());
                    all.extend_from_slice(current);
                    all.extend_from_slice(g.changed);
                    all.sort_unstable();
                    all.dedup();
                    let tc_tick = crate::host::sys::sift_cache_tick();
                    SJ.with(|s| {
                        let mut st = s.borrow_mut();
                        let slot = crate::datum_cache::memo_slot(&mut st.g_slot, GROUPS_MEMO_N, c"groups_memo_ring");
                        st.g_memo[slot] = GroupsMemoEntry {
                            used: tc_tick,
                            index: idx_oid,
                            scope: g.j.scope,
                            gen_val,
                            lineage: stamp.lineage,
                            xmin: stamp.xmin,
                            keys: g.keys.to_vec(),
                            groups: all,
                        };
                    });
                }
                if !now_ptr.is_null() {
                    crate::pg_prim::sift_cpg_pfree(now_ptr.cast());
                }
            }
            add(g.changed);
            Ok(())
        };
        crate::guard::run_ffi(eb, _f)
    }
}
pub(super) fn journals_changed(
    j: &ScopeJournals,
    stamp: &ScopeStamps,
    snap: &HostSnap,
    cap: u32,
    keys: Option<&[i64]>,
    km: Option<&SiftKeyMap>,
    out: &mut SiftConnKeysC,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut k = [SiftConnKeysC::default(); SIFT_SCOPE_JOURNALS];
        let mut why = SIFT_CONN_OK;
        let mut via_added = false;
        for idx in 0..j.n {
            if why != SIFT_CONN_OK {
                break;
            }
            // The third hop may synchronously request the groups changed by the second.
            let group_tags;
            let mut tags = ptr::null_mut();
            if let Some(keys) = keys
                && j.skey[idx] != 0
            {
                let att = j.skey[idx];
                if idx == 2 {
                    group_tags = GroupTagsCtx {
                        j,
                        snap,
                        keys,
                        km,
                        stamp: &stamp[1],
                        changed: sift_pg_base::guard::opt_slice(k[1].keys, k[1].n as usize),
                    };
                    tags = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
                        super::ffi::sift_sc_lazy_tags(att, ptr::from_ref(&group_tags).cast_mut().cast(), out, eb)
                    })?;
                } else {
                    tags = sift_pg_base::guard::host_out(ptr::null_mut(), |out, eb| {
                        super::ffi::sift_sc_tags(
                            att,
                            keys.as_ptr().cast_mut(),
                            keys.len() as u32,
                            km.map_or(ptr::null_mut(), SiftKeyMap::as_ptr),
                            out,
                            eb,
                        )
                    })?;
                }
            }
            let cc_why: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::ffi::sift_sc_changed_by(
                    j.index,
                    j.rel[idx].cast(),
                    j.jidx[idx].cast(),
                    &stamp[idx],
                    snap.as_ptr(),
                    cap,
                    tags.cast(),
                    &mut k[idx],
                    output,
                    eb,
                )
            })?;
            why = cc_why;
            if idx == 2 {
                via_added = tags
                    .cast::<SiftConnTagsC>()
                    .as_ref()
                    .is_some_and(|t| t.fill.is_none() && !t.all && !t.saw_untagged);
            }
        }
        if why == SIFT_CONN_OK && j.n == 1 {
            *out = k[0];
            return Ok(why);
        }
        if why == SIFT_CONN_OK {
            let mut gm_members: *mut i64 = Default::default();
            let gm_count: u32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::ffi::sift_sc_group_members(
                    j.rel[2].cast(),
                    snap.as_ptr(),
                    &k[1],
                    j.via_btree,
                    cap,
                    j.via,
                    j.member,
                    &mut gm_members,
                    output,
                    eb,
                )
            })?;
            let gbuf_m = gm_members;
            let gbuf_n = gm_count;
            let mut overflow = false;
            let mut m_keys = ptr::null_mut();
            let mut m_kept = ptr::null_mut();
            let mut m_added = ptr::null_mut();
            let mut m_n: u32 = 0;
            let merge_res = sift_rs_f2b_journal_merge_two_path(
                k[0].keys,
                k[0].kept,
                k[0].added,
                k[0].n,
                k[2].keys,
                k[2].kept,
                k[2].added,
                k[2].n,
                gbuf_m,
                gbuf_n,
                cap,
                via_added,
                &mut overflow,
                &mut m_keys,
                &mut m_kept,
                &mut m_added,
                &mut m_n,
            );
            if !gbuf_m.is_null() {
                crate::pg_prim::sift_cpg_pfree(gbuf_m.cast());
            }
            merge_res?;
            if overflow {
                why = SIFT_CONN_OVERFLOW;
            } else {
                *out = SiftConnKeysC { keys: m_keys, kept: m_kept, added: m_added, n: m_n, cap: m_n, nkept: 0 };
            }
        }
        for item in k.iter_mut().take(j.n) {
            super::host_b2::conn_keys_free((item as *mut SiftConnKeysC).cast());
        }
        Ok(why)
    }
}
/* ---- Exported FFI entrypoints ---- */
pub unsafe fn sift_rs_scope_has_journal(index: &HostRel, scope: c_int, out: *mut bool) -> Result<(), SiftError> {
    let mut j = ScopeJournals::empty(index.as_ptr(), scope);
    let ok = journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)?;
    j.close()?;
    unsafe { *out = ok };
    Ok(())
}
pub unsafe fn sift_rs_scope_two_paths(index: &HostRel, out: &mut bool) -> Result<(), SiftError> {
    let (_, _, c_joined, _) = unsafe { super::host_b2::specs_info(index, -1) }?;
    *out = c_joined;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_scope_probe_arm(fail_at: c_int) {
    SJ.with(|s| {
        let mut g = s.borrow_mut();
        g.fail_at = fail_at;
        g.steps = 0;
    });
}
pub unsafe extern "C" fn sift_rs_scope_probe_open_close(
    index: *mut HostRel,
    scope: c_int,
    counted_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut j = ScopeJournals::empty(index, scope);
            let res = journals_open(&*index, scope, ACCESS_SHARE_LOCK as i64, &mut j);
            SJ.with(|s| s.borrow_mut().fail_at = 0);
            *counted_out = j.n as c_int;
            let close_res = j.close();
            res.map(|_| ()).and(close_res)
        };
        crate::guard::run_ffi(eb, _f)
    }
}
pub fn sift_rs_scope_take(
    index: &HostRel,
    scope: c_int,
    snap: &HostSnap,
    stamp: &mut ScopeStamps,
    why_out: &mut c_int,
) -> Result<(), SiftError> {
    stamp.fill(SiftConnStampC::default());
    let mut j = ScopeJournals::empty(index.as_ptr(), scope);
    let mut why = SIFT_CONN_NO_JOURNAL;
    let res = (|| -> Result<(), SiftError> {
        if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
            why = take_journals_loop(&j, snap, stamp)?;
        }
        Ok(())
    })();
    let cr = j.close();
    res.and(cr)?;
    *why_out = why;
    Ok(())
}
pub fn sift_rs_scope_vouch(
    index: &HostRel,
    scope: c_int,
    stamp: &ScopeStamps,
    snap: &HostSnap,
    why_out: &mut c_int,
) -> Result<(), SiftError> {
    let mut j = ScopeJournals::empty(index.as_ptr(), scope);
    let mut why = SIFT_CONN_NO_JOURNAL;
    let res = (|| -> Result<(), SiftError> {
        if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
            why = SIFT_CONN_OK;
            for i in 0..j.n {
                if why != SIFT_CONN_OK {
                    break;
                }
                let c_why: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                    super::ffi::sift_sc_vouches(
                        j.index,
                        j.rel[i].cast(),
                        j.jidx[i].cast(),
                        &stamp[i],
                        snap.as_ptr(),
                        output,
                        eb,
                    )
                })?;
                why = c_why;
            }
        }
        Ok(())
    })();
    let cr = j.close();
    res.and(cr)?;
    *why_out = why;
    Ok(())
}
pub fn sift_rs_scope_changed(
    index: &HostRel,
    scope: c_int,
    stamp: &ScopeStamps,
    snap: &HostSnap,
    cap: u32,
    keys: Option<&[i64]>,
    km: Option<&SiftKeyMap>,
) -> Result<(SiftConnKeysC, c_int), SiftError> {
    let mut out = SiftConnKeysC::default();
    let mut j = ScopeJournals::empty(index.as_ptr(), scope);
    let mut why = SIFT_CONN_NO_JOURNAL;
    let res = (|| -> Result<(), SiftError> {
        if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
            why = journals_changed(&j, stamp, snap, cap, keys, km, &mut out)?;
        }
        Ok(())
    })();
    let cr = j.close();
    res.and(cr)?;
    Ok((out, why))
}
pub unsafe fn sift_rs_scope_journal_tagatt(
    owner: u32,
    heap: &HostRel,
    index: &HostRel,
    out_att: &mut i16,
) -> Result<(), SiftError> {
    let c_att = unsafe { super::host_b2::tagatt(u64::from(owner), heap.as_ptr().cast(), index.as_ptr().cast()) }?;
    *out_att = c_att as i16;
    Ok(())
}
pub unsafe fn sift_rs_scope_start(index: &HostRel, read_after: bool) -> Result<(), SiftError> {
    let bc_upgrade = unsafe { crate::ks::sift_ks_binary_upgrade() };
    if bc_upgrade {
        return Ok(());
    }
    let nscope = (super::decl::specs_count(index)? as usize).min(SIFT_SCOPE_MAX);
    let mut js: Vec<ScopeJournals> = (0..nscope).map(|i| ScopeJournals::empty(index.as_ptr(), i as c_int)).collect();
    let mut all: Vec<(*mut c_void, *mut c_void, i16)> = Vec::new();
    let mut rel_oids: Vec<u32> = Vec::new();
    let mut jidx_oids: Vec<u32> = Vec::new();
    let run_res = (|| -> Result<(), SiftError> {
        for (i, ji) in js.iter_mut().enumerate() {
            if journals_open(index, i as c_int, ACCESS_SHARE_LOCK as i64, ji)? {
                for k in 0..ji.n {
                    all.push((ji.rel[k], ji.jidx[k], ji.skey[k]));
                    rel_oids.push(unsafe { (*ji.rel[k].cast::<sift_abi::HostRel>()).oid() });
                    jidx_oids.push(unsafe { (*ji.jidx[k].cast::<sift_abi::HostRel>()).oid() });
                }
            }
        }
        if !all.is_empty() {
            let mut ordered = vec![0u32; all.len()];
            let mut nordered = 0u32;
            unsafe {
                sift_rs_f2b_journal_order_start(
                    rel_oids.as_ptr(),
                    jidx_oids.as_ptr(),
                    all.len() as u32,
                    ordered.as_mut_ptr(),
                    &mut nordered,
                )
            }?;
            for &idx in &ordered[..nordered as usize] {
                let (rel, jidx, skey) = all[idx as usize];
                unsafe {
                    sift_pg_base::host_result!(super::ffi::sift_sc_enable(rel.cast(), jidx.cast(), read_after, skey))
                }?;
            }
        }
        Ok(())
    })();
    let mut close_err = None;
    for ji in &mut js {
        if let Err(e) = ji.close() {
            close_err.get_or_insert(e);
        }
    }
    run_res?;
    if let Some(e) = close_err {
        return Err(e);
    }
    Ok(())
}
pub(super) fn take_journals_loop(
    j: &ScopeJournals,
    snap: &HostSnap,
    stamp: &mut ScopeStamps,
) -> Result<c_int, SiftError> {
    let mut why = SIFT_CONN_OK;
    for i in 0..j.n {
        let c_why: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            super::ffi::sift_sc_take(j.rel[i].cast(), j.jidx[i].cast(), snap.as_ptr(), &mut stamp[i], output, eb)
        })?;
        let jwhy = c_why;
        if jwhy != SIFT_CONN_OK && why == SIFT_CONN_OK {
            why = jwhy;
        }
    }
    Ok(why)
}
