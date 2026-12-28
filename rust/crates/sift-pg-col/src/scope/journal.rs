use crate::abi::consts::SIFT_CONN_NO_JOURNAL;
pub(super) use crate::abi::consts::SIFT_CONN_OK;
use crate::abi::consts::SIFT_CONN_OVERFLOW;
use crate::abi::consts::SIFT_SCOPE_MAX;
pub(super) use crate::common::SIFT_SCOPE_JOURNALS;
use crate::host::f2::{sift_rs_f2b_journal_merge_two_path, sift_rs_f2b_journal_order_start};
use crate::pg_prim::sift_cpg_rel_oid;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const JOURNAL_MEMO_N: usize = 4;
const GROUPS_MEMO_N: usize = 4;
const GROUPS_MEMO_KEYS: usize = 64;
const GROUPS_MEMO_GROUPS: usize = 4096;
pub(super) use crate::abi::consts::ACCESS_SHARE_LOCK;
/// C-ABI mirror of `SiftConnStamp` (`src/col/api/meta.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftConnStampC {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}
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
    pub take: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *mut HostSnap,
        *mut SiftConnStampC,
    ) -> c_int,
    pub vouches: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *const SiftConnStampC,
        *mut HostSnap,
    ) -> c_int,
    pub inserted_rows:
        unsafe extern "C" fn(*mut HostRel, *mut HostRel, *const SiftConnStampC) -> u64,
    pub changed: unsafe extern "C" fn(
        *mut HostRel,
        *mut HostRel,
        *const SiftConnStampC,
        *mut HostSnap,
        u32,
        bool,
        *mut SiftConnKeysC,
    ) -> c_int,
    pub unchanged: Option<
        unsafe extern "C" fn(
            *mut HostRel,
            *mut HostRel,
            *const SiftConnStampC,
            *mut HostSnap,
        ) -> bool,
    >,
    pub state: unsafe extern "C" fn(*mut HostRel, *mut u64, *mut u64) -> bool,
    pub alter: unsafe extern "C" fn(*mut HostRel, *mut HostRel),
    pub fill: unsafe extern "C" fn(*mut HostRel, *mut sift_abi::HostCallInfo) -> usize,
}
impl Default for SiftConnKeysC {
    fn default() -> Self {
        Self {
            keys: ptr::null_mut(),
            kept: ptr::null_mut(),
            added: ptr::null_mut(),
            n: 0,
            cap: 0,
            nkept: 0,
        }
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
#[derive(Clone, Default)]
struct GroupsMemoEntry {
    used: u64,
    index: u32,
    scope: c_int,
    gen_val: u64,
    lineage: u64,
    xmin: u32,
    keys: Vec<i64>,
    groups: Vec<i64>,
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
        let c_index: *mut HostRel =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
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
        unsafe { sift_pg_base::host_result!(super::host_b2::step_err(i64::from(steps))) }?;
    }
    Ok(())
}
pub(super) fn catmemo_begin(which: i32) -> Result<u64, SiftError> {
    sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::ffi::sift_sc_memo_begin(which, output, eb)
    })
}
pub(super) fn journals_open(
    index: *mut HostRel,
    scope: c_int,
    lock: i64,
    j_out: &mut ScopeJournals,
) -> Result<bool, SiftError> {
    *j_out = ScopeJournals::empty(index, scope);
    let mut c_count: i64 = Default::default();
    let mut c_paths: i64 = Default::default();
    let c_fact: u64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::specs_info(
            index.cast(),
            i64::from(scope),
            &mut c_count,
            &mut c_paths,
            &mut Default::default(),
            output,
            eb,
        )
    })?;
    let nscopes = c_count as c_int;
    let njournals = c_paths as usize;
    let fact_oid = c_fact as u32;
    if nscopes == 0 || scope < 0 || scope >= nscopes {
        return Ok(false);
    }
    let idx_oid = unsafe { sift_cpg_rel_oid(index) };
    let gen_val = catmemo_begin(0)?;
    let memo_hit = SJ.with(|s| {
        s.borrow()
            .j_memo
            .iter()
            .copied()
            .find(|m| m.index == idx_oid && m.scope == scope && m.gen_val == gen_val)
    });
    if let Some(m) = memo_hit {
        super::host_b2::memo_hit();
        j_out.via_btree = m.via_btree;
        j_out.via = m.via;
        j_out.member = m.member;
        for j in 0..m.n {
            journal_step()?;
            j_out.skey[j] = m.skey[j];
            let tc_relation: *mut HostRel =
                sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                    crate::pg_prim::sift_cpg_table_open(m.rel[j], ACCESS_SHARE_LOCK, output, eb)
                })?;
            j_out.add(tc_relation, m.jidx[j], lock)?;
        }
        return Ok(true);
    }
    let hc_relation: *mut HostRel =
        sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            crate::pg_prim::sift_cpg_table_open(fact_oid, ACCESS_SHARE_LOCK, output, eb)
        })?;
    let heap = hc_relation;
    let loop_res = (|| -> Result<bool, SiftError> {
        for j in 0..njournals {
            journal_step()?;
            let mut rc_relation = core::ptr::null_mut();
            let mut rc_btree: u64 = Default::default();
            let mut rc_journal: u64 = Default::default();
            let mut rc_member: i64 = Default::default();
            let rc_key: i64 =
                sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                    super::host_b2::resolve_hop(super::host_b2::ResolveHopArgs {
                        arg_heap: heap.cast(),
                        arg_index: index.cast(),
                        arg_scope: i64::from(scope),
                        arg_hop: j as i64,
                        out_relation: &mut rc_relation,
                        out_btree: &mut rc_btree,
                        out_journal: &mut rc_journal,
                        out_member: &mut rc_member,
                        out_key: output,
                        eb,
                    })
                })?;
            let rel = rc_relation;
            let btree = rc_btree as u32;
            let joid = rc_journal as u32;
            let a = rc_member as i16;
            let b = rc_key as i16;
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
            entry.rel[j] = unsafe { sift_cpg_rel_oid(j_out.rel[j].cast()) };
            entry.jidx[j] = unsafe { sift_cpg_rel_oid(j_out.jidx[j].cast()) };
        }
        SJ.with(|s| {
            let mut g = s.borrow_mut();
            let slot =
                crate::datum_cache::memo_slot(&mut g.j_slot, JOURNAL_MEMO_N, c"journal_memo_ring");
            g.j_memo[slot] = entry;
        });
    }
    Ok(true)
}
/* ---- Groups memo cache callbacks ---- */
pub extern "C" fn sift_rs_sj_groups_oldest() -> u64 {
    SJ.with(|s| {
        s.borrow()
            .g_memo
            .iter()
            .filter(|m| !m.groups.is_empty())
            .map(|m| m.used)
            .min()
            .unwrap_or(0)
    })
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
    snap: *mut HostSnap,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    stamp: *const SiftConnStampC,
    changed: *const SiftConnKeysC,
}
fn groups_memo_usable(g: &GroupTagsCtx<'_>) -> Result<bool, SiftError> {
    let c_valid = unsafe { crate::ks::sift_ks_top_xid_valid() };
    if c_valid || (g.nkeys as usize) > GROUPS_MEMO_KEYS {
        return Ok(false);
    }
    if !g.km.is_null() {
        for i in 0..(g.nkeys as usize) {
            if unsafe { *g.keys.add(i) } < 0 {
                return Ok(false);
            }
        }
    }
    Ok(true)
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
            let idx_oid = sift_cpg_rel_oid(g.j.index);
            let stamp = *g.stamp;
            let key_slice = if g.nkeys > 0 {
                core::slice::from_raw_parts(g.keys, g.nkeys as usize)
            } else {
                &[]
            };
            let usable = groups_memo_usable(g)?;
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
                            && m.keys == key_slice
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
                super::host_b2::tags_add(
                    tags,
                    groups.as_ptr().cast_mut().cast(),
                    groups.len() as u64,
                );
            } else {
                let mut fc_groups: *mut i64 = Default::default();
                let fc_ngroups: u32 =
                    sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                        super::ffi::sift_sc_groups(
                            g.j.index,
                            g.j.scope,
                            g.km.cast(),
                            g.snap,
                            g.keys,
                            g.nkeys,
                            &mut fc_groups,
                            output,
                            eb,
                        )
                    })?;
                let now_ptr = fc_groups;
                let now_n = fc_ngroups as usize;
                super::host_b2::tags_add(tags, now_ptr.cast(), now_n as u64);
                let ch = &*g.changed;
                if usable
                    && super::ffi::sift_sc_memo_valid(1, gen_val)
                    && now_n + (ch.n as usize) <= GROUPS_MEMO_GROUPS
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
                    let mut all = Vec::with_capacity(now_n + (ch.n as usize));
                    if now_n > 0 {
                        all.extend_from_slice(core::slice::from_raw_parts(now_ptr, now_n));
                    }
                    if ch.n > 0 {
                        all.extend_from_slice(core::slice::from_raw_parts(ch.keys, ch.n as usize));
                    }
                    all.sort_unstable();
                    all.dedup();
                    let tc_tick = crate::host::sys::sift_cache_tick();
                    SJ.with(|s| {
                        let mut st = s.borrow_mut();
                        let slot = crate::datum_cache::memo_slot(
                            &mut st.g_slot,
                            GROUPS_MEMO_N,
                            c"groups_memo_ring",
                        );
                        st.g_memo[slot] = GroupsMemoEntry {
                            used: tc_tick,
                            index: idx_oid,
                            scope: g.j.scope,
                            gen_val,
                            lineage: stamp.lineage,
                            xmin: stamp.xmin,
                            keys: key_slice.to_vec(),
                            groups: all,
                        };
                    });
                }
                if !now_ptr.is_null() {
                    crate::pg_prim::sift_cpg_pfree(now_ptr.cast());
                }
            }
            let ch = &*g.changed;
            {
                super::host_b2::tags_add(tags, ch.keys.cast(), u64::from(ch.n));
                Ok(())
            }
        };
        crate::guard::run_ffi(eb, _f)
    }
}
pub(super) struct JournalsChangedArgs<'a0, 'a1> {
    pub(super) j: &'a0 ScopeJournals,
    pub(super) stamp: *const SiftConnStampC,
    pub(super) snap: *mut HostSnap,
    pub(super) cap: u32,
    pub(super) keys: *const i64,
    pub(super) nkeys: u32,
    pub(super) km: *mut c_void,
    pub(super) out: &'a1 mut SiftConnKeysC,
}
pub(super) fn journals_changed(
    JournalsChangedArgs {
        j,
        stamp,
        snap,
        cap,
        keys,
        nkeys,
        km,
        out,
    }: JournalsChangedArgs<'_, '_>,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut k = [SiftConnKeysC::default(); SIFT_SCOPE_JOURNALS];
        let mut why = SIFT_CONN_OK;
        let mut g = GroupTagsCtx {
            j,
            snap,
            keys,
            nkeys,
            km,
            stamp: stamp.add(1),
            changed: ptr::null(),
        };
        let mut via_tags: *mut c_void = ptr::null_mut();
        for idx in 0..j.n {
            if why != SIFT_CONN_OK {
                break;
            }
            g.changed = &k[1];
            let mut tags = ptr::null_mut();
            if !keys.is_null() && j.skey[idx] != 0 {
                let tc_tags = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                    super::host_b2::tags_make(
                        idx as i64,
                        i64::from(j.skey[idx]),
                        if idx == 2 {
                            (&g as *const GroupTagsCtx<'_>).cast_mut().cast()
                        } else {
                            keys.cast_mut().cast()
                        },
                        km,
                        u64::from(nkeys),
                        output,
                        eb,
                    )
                })?;
                tags = tc_tags;
            }
            let cc_why: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::ffi::sift_sc_changed_by(
                    j.index,
                    j.rel[idx].cast(),
                    j.jidx[idx].cast(),
                    stamp.add(idx),
                    snap,
                    cap,
                    tags.cast(),
                    &mut k[idx],
                    output,
                    eb,
                )
            })?;
            why = cc_why;
            if idx == 2 {
                via_tags = tags;
            }
        }
        if why == SIFT_CONN_OK && j.n == 1 {
            *out = k[0];
            return Ok(why);
        }
        if why == SIFT_CONN_OK {
            let mut vc_added: bool = Default::default();
            super::host_b2::tags_via_added(via_tags.cast(), &mut vc_added);
            let via_added = vc_added;
            let mut gm_members: *mut i64 = Default::default();
            let gm_count: u32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::ffi::sift_sc_group_members(
                    j.rel[2].cast(),
                    snap,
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
                *out = SiftConnKeysC {
                    keys: m_keys,
                    kept: m_kept,
                    added: m_added,
                    n: m_n,
                    cap: m_n,
                    nkept: 0,
                };
            }
        }
        for item in k.iter_mut().take(j.n) {
            super::host_b2::conn_keys_free((item as *mut SiftConnKeysC).cast());
        }
        Ok(why)
    }
}
/* ---- Exported FFI entrypoints ---- */
pub unsafe fn sift_rs_scope_has_journal(
    index: *mut HostRel,
    scope: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    let mut j = ScopeJournals::empty(index, scope);
    let ok = journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)?;
    j.close()?;
    unsafe { *out = ok };
    Ok(())
}
pub unsafe fn sift_rs_scope_two_paths(
    index: *mut HostRel,
    out: &mut bool,
) -> Result<(), SiftError> {
    let c_joined: bool = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::specs_info(
            index.cast(),
            -1,
            &mut Default::default(),
            &mut Default::default(),
            output,
            &mut Default::default(),
            eb,
        )
    })?;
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
            let res = journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j);
            SJ.with(|s| s.borrow_mut().fail_at = 0);
            *counted_out = j.n as c_int;
            let close_res = j.close();
            res.map(|_| ()).and(close_res)
        };
        crate::guard::run_ffi(eb, _f)
    }
}
pub unsafe fn sift_rs_scope_take(
    index: *mut HostRel,
    scope: c_int,
    snap: *mut HostSnap,
    stamp: *mut SiftConnStampC,
    why_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        for i in 0..SIFT_SCOPE_JOURNALS {
            *stamp.add(i) = SiftConnStampC::default();
        }
        let mut j = ScopeJournals::empty(index, scope);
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
}
pub unsafe fn sift_rs_scope_vouch(
    index: *mut HostRel,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut HostSnap,
    why_out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut j = ScopeJournals::empty(index, scope);
        let mut why = SIFT_CONN_NO_JOURNAL;
        let res = (|| -> Result<(), SiftError> {
            if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
                why = SIFT_CONN_OK;
                for i in 0..j.n {
                    if why != SIFT_CONN_OK {
                        break;
                    }
                    let c_why: i32 =
                        sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                            super::ffi::sift_sc_vouches(
                                j.index,
                                j.rel[i].cast(),
                                j.jidx[i].cast(),
                                stamp.add(i),
                                snap,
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
}
#[derive(Debug)]
pub struct SiftRsScopeChangedArgs {
    pub index: *mut HostRel,
    pub scope: c_int,
    pub stamp: *const SiftConnStampC,
    pub snap: *mut HostSnap,
    pub cap: u32,
    pub keys: *const i64,
    pub nkeys: u32,
    pub km: *mut c_void,
    pub out: *mut SiftConnKeysC,
    pub why_out: *mut c_int,
}
pub unsafe fn sift_rs_scope_changed(
    SiftRsScopeChangedArgs {
        index,
        scope,
        stamp,
        snap,
        cap,
        keys,
        nkeys,
        km,
        out,
        why_out,
    }: SiftRsScopeChangedArgs,
) -> Result<(), SiftError> {
    unsafe {
        *out = SiftConnKeysC::default();
        let mut j = ScopeJournals::empty(index, scope);
        let mut why = SIFT_CONN_NO_JOURNAL;
        let res = (|| -> Result<(), SiftError> {
            if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
                why = journals_changed(JournalsChangedArgs {
                    j: &j,
                    stamp,
                    snap,
                    cap,
                    keys,
                    nkeys,
                    km,
                    out: &mut *out,
                })?;
            }
            Ok(())
        })();
        let cr = j.close();
        res.and(cr)?;
        *why_out = why;
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_journal_tagatt(
    owner: u32,
    heap: *mut HostRel,
    index: *mut HostRel,
    out_att: &mut i16,
) -> Result<(), SiftError> {
    let c_att: i64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_b2::tagatt(u64::from(owner), heap.cast(), index.cast(), output, eb)
    })?;
    *out_att = c_att as i16;
    Ok(())
}
pub unsafe fn sift_rs_scope_start(index: *mut HostRel, read_after: bool) -> Result<(), SiftError> {
    let bc_upgrade = unsafe { crate::ks::sift_ks_binary_upgrade() };
    if bc_upgrade {
        return Ok(());
    }
    let nscope = (super::decl::specs_count(index)? as usize).min(SIFT_SCOPE_MAX);
    let mut js: Vec<ScopeJournals> = (0..nscope)
        .map(|i| ScopeJournals::empty(index, i as c_int))
        .collect();
    let mut all: Vec<(*mut c_void, *mut c_void, i16)> = Vec::new();
    let mut rel_oids: Vec<u32> = Vec::new();
    let mut jidx_oids: Vec<u32> = Vec::new();
    let run_res = (|| -> Result<(), SiftError> {
        for (i, ji) in js.iter_mut().enumerate() {
            if journals_open(index, i as c_int, ACCESS_SHARE_LOCK as i64, ji)? {
                for k in 0..ji.n {
                    all.push((ji.rel[k], ji.jidx[k], ji.skey[k]));
                    rel_oids.push(unsafe { sift_cpg_rel_oid(ji.rel[k].cast()) });
                    jidx_oids.push(unsafe { sift_cpg_rel_oid(ji.jidx[k].cast()) });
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
                    sift_pg_base::host_result!(super::ffi::sift_sc_enable(
                        rel.cast(),
                        jidx.cast(),
                        read_after,
                        skey
                    ))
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
    snap: *mut HostSnap,
    stamp: *mut SiftConnStampC,
) -> Result<c_int, SiftError> {
    let mut why = SIFT_CONN_OK;
    for i in 0..j.n {
        let c_why: i32 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            super::ffi::sift_sc_take(
                j.rel[i].cast(),
                j.jidx[i].cast(),
                snap,
                stamp.add(i),
                output,
                eb,
            )
        })?;
        let jwhy = c_why;
        if jwhy != SIFT_CONN_OK && why == SIFT_CONN_OK {
            why = jwhy;
        }
    }
    Ok(why)
}
