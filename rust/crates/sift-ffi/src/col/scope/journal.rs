//! Rust orchestration for scope change-journals, memo caches, refresh pricing, and
//! staleness checks (`col_scope_journal.c`).

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::col::pg_prim::{CpgCall, cpg_call, sift_cpg_rel_oid};
use crate::f2b_scope_ffi::scope_state_extra_ffi::{
    sift_rs_f2b_journal_merge_two_path, sift_rs_f2b_journal_order_start,
};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CONN_NO_JOURNAL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CONN_OVERFLOW;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_SCOPE_MAX;
pub(super) use crate::col::common::SIFT_SCOPE_JOURNALS;
pub(super) use crate::table::common::SIFT_CONN_OK;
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

/// C-ABI mirror of `SiftConnKeys` (`src/col/api/journal.h`).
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

pub(super) use crate::col::scope::host_b::sift_cpg_sj_op;

// Op codes handled by `sift_cpg_sj_op` in `src/host_pg/col_scope_journal.c`.
const OP_SPECS_INFO: i32 = 1;
use crate::col::common::{OP_CATMEMO_BEGIN, OP_CATMEMO_VALID};
const OP_TABLE_OPEN: i32 = 4;
const OP_TABLE_CLOSE: i32 = 5;
const OP_INDEX_OPEN: i32 = 6;
const OP_INDEX_CLOSE: i32 = 7;
const OP_RESOLVE_HOP: i32 = 8;
pub(super) const OP_CONN_TAKE: i32 = 9;
const OP_CONN_VOUCHES: i32 = 10;
const OP_CONN_CHANGED_BY: i32 = 11;
pub(super) const OP_CONN_KEYS_FREE: i32 = 12;
const OP_GROUP_MEMBERS: i32 = 13;
const OP_GROUPS_FETCH: i32 = 14;
const OP_TAGS_ADD: i32 = 15;
const OP_TAGS_MAKE: i32 = 16;
const OP_TAGS_VIA_ADDED: i32 = 17;
const OP_START_ENABLE: i32 = 18;
pub(super) const OP_STALE_OPEN: i32 = 19;
pub(super) const OP_STALE_CLOSE: i32 = 20;
pub(super) const OP_DIR_SUMMARY: i32 = 21;
pub(super) const OP_SCOPE_FLOOR_GET: i32 = 22;
const OP_TAGATT: i32 = 23;
const OP_MEMO_HIT: i32 = 24;
const OP_TOP_XID_VALID: i32 = 25;
const OP_CACHE_REG: i32 = 26;
const OP_CACHE_TICK: i32 = 27;
const OP_STEP_ERR: i32 = 28;
const OP_IS_BINARY_UPGRADE: i32 = 29;
pub(super) const OP_CONN_ROWS: i32 = 30;
pub(super) const OP_REFRESH_PRICE: i32 = 31;
pub(super) const OP_SCOPE_REFRESH_PCT: i32 = 32;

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
    j_slot: usize,
    g_memo: Vec<GroupsMemoEntry>,
    g_slot: usize,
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

thread_local! {
    static SJ: RefCell<ScopeJournalGlobals> = RefCell::new(ScopeJournalGlobals::new());
}

pub(super) struct ScopeJournals {
    index: *mut c_void,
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
    pub(super) fn empty(index: *mut c_void, scope: c_int) -> Self {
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
        let mut first_err: Option<SiftError> = None;
        while self.n > 0 {
            self.n -= 1;
            let jidx = self.jidx[self.n];
            let rel = self.rel[self.n];
            let mut c = CpgCall::default();
            c.p[0] = jidx;
            if let Err(e) = cpg_call(sift_cpg_sj_op, OP_INDEX_CLOSE, &mut c) {
                first_err.get_or_insert(e);
            }
            c.p[0] = rel;
            if let Err(e) = cpg_call(sift_cpg_sj_op, OP_TABLE_CLOSE, &mut c) {
                first_err.get_or_insert(e);
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(())
    }

    fn add(&mut self, rel: *mut c_void, joid: u32, lock: i64) -> Result<(), SiftError> {
        journal_step()?;
        let mut c = CpgCall::default();
        c.u[0] = u64::from(joid);
        c.i[0] = lock;
        cpg_call(sift_cpg_sj_op, OP_INDEX_OPEN, &mut c)?;
        self.jidx[self.n] = c.p[0];
        self.rel[self.n] = rel;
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
        let mut c = CpgCall::default();
        c.i[0] = i64::from(steps);
        cpg_call(sift_cpg_sj_op, OP_STEP_ERR, &mut c)?;
    }
    Ok(())
}

fn catmemo_begin(which: i64) -> Result<u64, SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = which;
    cpg_call(sift_cpg_sj_op, OP_CATMEMO_BEGIN, &mut c)?;
    Ok(c.u[0])
}

fn catmemo_valid(which: i64, gen_val: u64) -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    c.i[0] = which;
    c.u[0] = gen_val;
    cpg_call(sift_cpg_sj_op, OP_CATMEMO_VALID, &mut c)?;
    Ok(c.b[0])
}

pub(super) fn journals_open(
    index: *mut c_void,
    scope: c_int,
    lock: i64,
    j_out: &mut ScopeJournals,
) -> Result<bool, SiftError> {
    *j_out = ScopeJournals::empty(index, scope);
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[0] = i64::from(scope);
    cpg_call(sift_cpg_sj_op, OP_SPECS_INFO, &mut c)?;
    let nscopes = c.i[0] as c_int;
    let njournals = c.i[1] as usize;
    let fact_oid = c.u[0] as u32;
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
        let mut hc = CpgCall::default();
        cpg_call(sift_cpg_sj_op, OP_MEMO_HIT, &mut hc)?;
        j_out.via_btree = m.via_btree;
        j_out.via = m.via;
        j_out.member = m.member;
        for j in 0..m.n {
            journal_step()?;
            j_out.skey[j] = m.skey[j];
            let mut tc = CpgCall::default();
            tc.u[0] = u64::from(m.rel[j]);
            tc.i[0] = ACCESS_SHARE_LOCK as i64;
            cpg_call(sift_cpg_sj_op, OP_TABLE_OPEN, &mut tc)?;
            j_out.add(tc.p[0], m.jidx[j], lock)?;
        }
        return Ok(true);
    }
    let mut hc = CpgCall::default();
    hc.u[0] = u64::from(fact_oid);
    hc.i[0] = ACCESS_SHARE_LOCK as i64;
    cpg_call(sift_cpg_sj_op, OP_TABLE_OPEN, &mut hc)?;
    let heap = hc.p[0];
    let loop_res = (|| -> Result<bool, SiftError> {
        for j in 0..njournals {
            journal_step()?;
            let mut rc = CpgCall::default();
            rc.p[0] = heap;
            rc.p[1] = index;
            rc.i[0] = i64::from(scope);
            rc.i[1] = j as i64;
            cpg_call(sift_cpg_sj_op, OP_RESOLVE_HOP, &mut rc)?;
            let rel = rc.p[2];
            let btree = rc.u[0] as u32;
            let joid = rc.u[1] as u32;
            let a = rc.i[2] as i16;
            let b = rc.i[3] as i16;
            if joid == 0 {
                if !rel.is_null() {
                    let mut cc = CpgCall::default();
                    cc.p[0] = rel;
                    cpg_call(sift_cpg_sj_op, OP_TABLE_CLOSE, &mut cc)?;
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
            j_out.add(rel, joid, lock)?;
        }
        Ok(true)
    })();
    let mut cc = CpgCall::default();
    cc.p[0] = heap;
    let close_res = cpg_call(sift_cpg_sj_op, OP_TABLE_CLOSE, &mut cc);
    let opened = loop_res?;
    close_res?;
    if !opened {
        return Ok(false);
    }
    if catmemo_valid(0, gen_val)? {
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
            entry.rel[j] = unsafe { sift_cpg_rel_oid(j_out.rel[j]) };
            entry.jidx[j] = unsafe { sift_cpg_rel_oid(j_out.jidx[j]) };
        }
        SJ.with(|s| {
            let mut g = s.borrow_mut();
            let slot = g.j_slot % JOURNAL_MEMO_N;
            g.j_slot = g.j_slot.wrapping_add(1);
            g.j_memo[slot] = entry;
        });
    }
    Ok(true)
}

/* ---- Groups memo cache callbacks ---- */

/// Returns the oldest tick in `groups_memo`, or 0 when empty.
#[unsafe(no_mangle)]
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

/// Evicts the least-recently-used `groups_memo` entry, returning true if one was freed.
#[unsafe(no_mangle)]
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

/// Evicts all `groups_memo` entries.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_sj_groups_evict_all() {
    SJ.with(|s| {
        for m in &mut s.borrow_mut().g_memo {
            *m = GroupsMemoEntry::default();
        }
    });
}

struct GroupTagsCtx<'a> {
    j: &'a ScopeJournals,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    stamp: *const SiftConnStampC,
    changed: *const SiftConnKeysC,
}

fn groups_memo_usable(g: &GroupTagsCtx<'_>) -> Result<bool, SiftError> {
    let mut c = CpgCall::default();
    cpg_call(sift_cpg_sj_op, OP_TOP_XID_VALID, &mut c)?;
    if c.b[0] || (g.nkeys as usize) > GROUPS_MEMO_KEYS {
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

/// Callback invoked from C `groups_fill_cb` when lazy via-relation tags are needed.
///
/// # Safety
/// `tags` and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_sj_groups_fill(
    tags: *mut c_void,
    arg: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let g = unsafe { &*arg.cast::<GroupTagsCtx<'_>>() };
        let gen_val = catmemo_begin(1)?;
        let idx_oid = unsafe { sift_cpg_rel_oid(g.j.index) };
        let stamp = unsafe { *g.stamp };
        let key_slice = if g.nkeys > 0 {
            unsafe { core::slice::from_raw_parts(g.keys, g.nkeys as usize) }
        } else {
            &[]
        };
        let usable = groups_memo_usable(g)?;
        let cached: Option<Vec<i64>> = if usable {
            let mut tc = CpgCall::default();
            cpg_call(sift_cpg_sj_op, OP_CACHE_TICK, &mut tc)?;
            let tick = tc.u[0];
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
            let mut hc = CpgCall::default();
            cpg_call(sift_cpg_sj_op, OP_MEMO_HIT, &mut hc)?;
            let mut ac = CpgCall::default();
            ac.p[0] = tags;
            ac.p[1] = groups.as_ptr().cast_mut().cast();
            ac.u[0] = groups.len() as u64;
            cpg_call(sift_cpg_sj_op, OP_TAGS_ADD, &mut ac)?;
        } else {
            let mut fc = CpgCall::default();
            fc.p[0] = g.j.index;
            fc.p[1] = g.km;
            fc.p[2] = g.snap;
            fc.p[3] = g.keys.cast_mut().cast();
            fc.i[0] = i64::from(g.j.scope);
            fc.u[0] = u64::from(g.nkeys);
            cpg_call(sift_cpg_sj_op, OP_GROUPS_FETCH, &mut fc)?;
            let now_ptr = fc.p[4].cast::<i64>();
            let now_n = fc.u[1] as usize;
            let mut ac = CpgCall::default();
            ac.p[0] = tags;
            ac.p[1] = now_ptr.cast();
            ac.u[0] = now_n as u64;
            cpg_call(sift_cpg_sj_op, OP_TAGS_ADD, &mut ac)?;
            let ch = unsafe { &*g.changed };
            if usable && catmemo_valid(1, gen_val)? && now_n + (ch.n as usize) <= GROUPS_MEMO_GROUPS
            {
                let need_reg = SJ.with(|s| {
                    let mut st = s.borrow_mut();
                    let r = !st.g_registered;
                    st.g_registered = true;
                    r
                });
                if need_reg {
                    let mut rc = CpgCall::default();
                    cpg_call(sift_cpg_sj_op, OP_CACHE_REG, &mut rc)?;
                }
                let mut all = Vec::with_capacity(now_n + (ch.n as usize));
                if now_n > 0 {
                    all.extend_from_slice(unsafe { core::slice::from_raw_parts(now_ptr, now_n) });
                }
                if ch.n > 0 {
                    all.extend_from_slice(unsafe {
                        core::slice::from_raw_parts(ch.keys, ch.n as usize)
                    });
                }
                all.sort_unstable();
                all.dedup();
                let mut tc = CpgCall::default();
                cpg_call(sift_cpg_sj_op, OP_CACHE_TICK, &mut tc)?;
                SJ.with(|s| {
                    let mut st = s.borrow_mut();
                    let slot = st.g_slot % GROUPS_MEMO_N;
                    st.g_slot = st.g_slot.wrapping_add(1);
                    st.g_memo[slot] = GroupsMemoEntry {
                        used: tc.u[0],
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
                unsafe { crate::col::pg_prim::sift_cpg_pfree(now_ptr.cast()) };
            }
        }
        let ch = unsafe { &*g.changed };
        let mut ac = CpgCall::default();
        ac.p[0] = tags;
        ac.p[1] = ch.keys.cast();
        ac.u[0] = u64::from(ch.n);
        cpg_call(sift_cpg_sj_op, OP_TAGS_ADD, &mut ac)
    })
}

pub(super) fn journals_changed(
    j: &ScopeJournals,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    out: &mut SiftConnKeysC,
) -> Result<c_int, SiftError> {
    let mut k = [SiftConnKeysC::default(); SIFT_SCOPE_JOURNALS];
    let mut why = SIFT_CONN_OK;
    let mut g = GroupTagsCtx {
        j,
        snap,
        keys,
        nkeys,
        km,
        stamp: unsafe { stamp.add(1) },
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
            let mut tc = CpgCall::default();
            tc.i[0] = idx as i64;
            tc.i[1] = i64::from(j.skey[idx]);
            tc.p[0] = if idx == 2 {
                (&g as *const GroupTagsCtx<'_>).cast_mut().cast()
            } else {
                keys.cast_mut().cast()
            };
            tc.p[1] = km;
            tc.u[0] = u64::from(nkeys);
            cpg_call(sift_cpg_sj_op, OP_TAGS_MAKE, &mut tc)?;
            tags = tc.p[2];
        }
        let mut cc = CpgCall::default();
        cc.p[0] = j.index;
        cc.p[1] = j.rel[idx];
        cc.p[2] = j.jidx[idx];
        cc.p[3] = unsafe { stamp.add(idx) }.cast_mut().cast();
        cc.p[4] = snap;
        cc.p[5] = tags;
        cc.u[0] = u64::from(cap);
        cc.u[1] = (&mut k[idx] as *mut SiftConnKeysC) as usize as u64;
        cpg_call(sift_cpg_sj_op, OP_CONN_CHANGED_BY, &mut cc)?;
        why = cc.i[0] as c_int;
        if idx == 2 {
            via_tags = tags;
        }
    }
    if why == SIFT_CONN_OK && j.n == 1 {
        *out = k[0];
        return Ok(why);
    }
    if why == SIFT_CONN_OK {
        let mut vc = CpgCall::default();
        vc.p[0] = via_tags;
        cpg_call(sift_cpg_sj_op, OP_TAGS_VIA_ADDED, &mut vc)?;
        let via_added = vc.b[0];
        let mut gm = CpgCall::default();
        gm.p[0] = j.rel[2];
        gm.p[1] = snap;
        gm.p[2] = &k[1] as *const SiftConnKeysC as *mut c_void;
        gm.u[0] = u64::from(j.via_btree);
        gm.u[1] = u64::from(cap);
        gm.i[0] = i64::from(j.via);
        gm.i[1] = i64::from(j.member);
        cpg_call(sift_cpg_sj_op, OP_GROUP_MEMBERS, &mut gm)?;
        let gbuf_m = gm.p[3].cast::<i64>();
        let gbuf_n = gm.u[2] as u32;
        let mut overflow = false;
        let mut m_keys: *mut i64 = ptr::null_mut();
        let mut m_kept: *mut bool = ptr::null_mut();
        let mut m_added: *mut bool = ptr::null_mut();
        let mut m_n: u32 = 0;
        let merge_res = crate::guard::host_try(|heb| unsafe {
            sift_rs_f2b_journal_merge_two_path(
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
                heb,
            )
        });
        if !gbuf_m.is_null() {
            unsafe { crate::col::pg_prim::sift_cpg_pfree(gbuf_m.cast()) };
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
        let mut fc = CpgCall::default();
        fc.p[0] = (item as *mut SiftConnKeysC).cast();
        cpg_call(sift_cpg_sj_op, OP_CONN_KEYS_FREE, &mut fc)?;
    }
    Ok(why)
}

/* ---- Exported FFI entrypoints ---- */

/// `sift_scope_has_journal` in Rust.
///
/// # Safety
/// `index`, `out`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_has_journal(
    index: *mut c_void,
    scope: c_int,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut j = ScopeJournals::empty(index, scope);
        let ok = journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)?;
        j.close()?;
        unsafe { *out = ok };
        Ok(())
    })
}

/// `sift_scope_two_paths` in Rust.
///
/// # Safety
/// `index` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_two_paths(
    index: *mut c_void,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.p[0] = index;
        c.i[0] = -1;
        cpg_call(sift_cpg_sj_op, OP_SPECS_INFO, &mut c)?;
        unsafe { *out = c.b[0] };
        Ok(())
    })
}

/// Sets or resets `SIFT_TESTING` journal open failure injection and runs `journals_open`.
///
/// # Safety
/// `index` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_probe_arm(fail_at: c_int) {
    SJ.with(|s| {
        let mut g = s.borrow_mut();
        g.fail_at = fail_at;
        g.steps = 0;
    });
}

/// Runs `journals_open` + `journals_close` for `sift_scope_journals_probe`.
///
/// # Safety
/// `index`, `counted_out`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_probe_open_close(
    index: *mut c_void,
    scope: c_int,
    counted_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut j = ScopeJournals::empty(index, scope);
        let res = journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j);
        SJ.with(|s| s.borrow_mut().fail_at = 0);
        unsafe { *counted_out = j.n as c_int };
        let close_res = j.close();
        res.map(|_| ()).and(close_res)
    })
}

/// `sift_scope_take` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_take(
    index: *mut c_void,
    scope: c_int,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
    why_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        for i in 0..SIFT_SCOPE_JOURNALS {
            unsafe { *stamp.add(i) = SiftConnStampC::default() };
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
        unsafe { *why_out = why };
        Ok(())
    })
}

/// `sift_scope_vouch` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_vouch(
    index: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    why_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut j = ScopeJournals::empty(index, scope);
        let mut why = SIFT_CONN_NO_JOURNAL;
        let res = (|| -> Result<(), SiftError> {
            if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
                why = SIFT_CONN_OK;
                for i in 0..j.n {
                    if why != SIFT_CONN_OK {
                        break;
                    }
                    let mut c = CpgCall::default();
                    c.p[0] = j.index;
                    c.p[1] = j.rel[i];
                    c.p[2] = j.jidx[i];
                    c.p[3] = unsafe { stamp.add(i) }.cast_mut().cast();
                    c.p[4] = snap;
                    cpg_call(sift_cpg_sj_op, OP_CONN_VOUCHES, &mut c)?;
                    why = c.i[0] as c_int;
                }
            }
            Ok(())
        })();
        let cr = j.close();
        res.and(cr)?;
        unsafe { *why_out = why };
        Ok(())
    })
}

/// `sift_scope_changed` in Rust.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_changed(
    index: *mut c_void,
    scope: c_int,
    stamp: *const SiftConnStampC,
    snap: *mut c_void,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    out: *mut SiftConnKeysC,
    why_out: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        unsafe { *out = SiftConnKeysC::default() };
        let mut j = ScopeJournals::empty(index, scope);
        let mut why = SIFT_CONN_NO_JOURNAL;
        let res = (|| -> Result<(), SiftError> {
            if journals_open(index, scope, ACCESS_SHARE_LOCK as i64, &mut j)? {
                why =
                    journals_changed(&j, stamp, snap, cap, keys, nkeys, km, unsafe { &mut *out })?;
            }
            Ok(())
        })();
        let cr = j.close();
        res.and(cr)?;
        unsafe { *why_out = why };
        Ok(())
    })
}

/// `sift_scope_journal_tagatt` in Rust.
///
/// # Safety
/// `heap`, `index`, `out_att`, and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_journal_tagatt(
    owner: u32,
    heap: *mut c_void,
    index: *mut c_void,
    out_att: *mut i16,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut c = CpgCall::default();
        c.u[0] = u64::from(owner);
        c.p[0] = heap;
        c.p[1] = index;
        cpg_call(sift_cpg_sj_op, OP_TAGATT, &mut c)?;
        unsafe { *out_att = c.i[0] as i16 };
        Ok(())
    })
}

/// `sift_scope_start` in Rust.
///
/// # Safety
/// `index` and `eb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_scope_start(
    index: *mut c_void,
    read_after: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let mut bc = CpgCall::default();
        cpg_call(sift_cpg_sj_op, OP_IS_BINARY_UPGRADE, &mut bc)?;
        if bc.b[0] {
            return Ok(());
        }
        let mut sc = CpgCall::default();
        sc.p[0] = index;
        sc.i[0] = -1;
        cpg_call(sift_cpg_sj_op, OP_SPECS_INFO, &mut sc)?;
        let nscope = (sc.i[0] as usize).min(SIFT_SCOPE_MAX);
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
                        rel_oids.push(unsafe { sift_cpg_rel_oid(ji.rel[k]) });
                        jidx_oids.push(unsafe { sift_cpg_rel_oid(ji.jidx[k]) });
                    }
                }
            }
            if !all.is_empty() {
                let mut ordered = vec![0u32; all.len()];
                let mut nordered = 0u32;
                crate::guard::host_try(|heb| unsafe {
                    sift_rs_f2b_journal_order_start(
                        rel_oids.as_ptr(),
                        jidx_oids.as_ptr(),
                        all.len() as u32,
                        ordered.as_mut_ptr(),
                        &mut nordered,
                        heb,
                    )
                })?;
                for &idx in &ordered[..nordered as usize] {
                    let (rel, jidx, skey) = all[idx as usize];
                    let mut ec = CpgCall::default();
                    ec.p[0] = rel;
                    ec.p[1] = jidx;
                    ec.b[0] = read_after;
                    ec.i[0] = i64::from(skey);
                    cpg_call(sift_cpg_sj_op, OP_START_ENABLE, &mut ec)?;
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
    })
}

pub(super) fn take_journals_loop(
    j: &ScopeJournals,
    snap: *mut c_void,
    stamp: *mut SiftConnStampC,
) -> Result<c_int, SiftError> {
    let mut why = SIFT_CONN_OK;
    for i in 0..j.n {
        let mut c = CpgCall::default();
        c.p[0] = j.rel[i];
        c.p[1] = j.jidx[i];
        c.p[2] = snap;
        c.p[3] = unsafe { stamp.add(i) }.cast();
        cpg_call(sift_cpg_sj_op, OP_CONN_TAKE, &mut c)?;
        let jwhy = c.i[0] as c_int;
        if jwhy != SIFT_CONN_OK && why == SIFT_CONN_OK {
            why = jwhy;
        }
    }
    Ok(why)
}
