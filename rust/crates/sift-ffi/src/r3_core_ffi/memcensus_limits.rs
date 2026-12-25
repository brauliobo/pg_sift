//! Rust cutover of `src/core/memcensus.c` and `src/core/limits.c` (`sift.test_limits` parser).

pub(crate) use crate::r3_core_ffi::crt::misc_host::{
    sift_r3_host_census_collect_sift_ctxs, sift_r3_host_census_kb, sift_r3_host_census_log,
    sift_r3_host_census_sample,
};
use core::cell::RefCell;
use core::ffi::c_char;

use super::{copy_cstr, cstr_or_empty, sift_r3_host_now_us};

/* ---- limits.c parser (under SIFT_TESTING) ---- */

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CLimitRow {
    pub id: *const c_char,
    pub macro_name: *const c_char,
    pub hooked: bool,
}

const MUST_BE_POSITIVE: [&str; 37] = [
    "f2_granule_rows",
    "owner_run",
    "fsm_release_batch",
    "fsm_root_slabs",
    "fsm_chain_slabs",
    "fsm_sparse_scan",
    "tbl_wbuf_min_kb",
    "max_wide_alloc_bytes",
    "s3_part_min",
    "rowbuf_rows",
    "rowbuf_elems",
    "bm25_facet_chunk_sbs",
    "probe_batch_bytes",
    "doc_terms",
    "defaults_total_bytes",
    "merge_fanin",
    "unit_rows",
    "compact_fanout",
    "compact_l0_fanout",
    "compact_l0_max",
    "compact_l1_max",
    "stage_fanin_cap",
    "write_buffer_kb",
    "table_vblocks",
    "star_join_parts",
    "super_fan_max",
    "par_build_workers",
    "maint_workers",
    "shared_tables",
    "arena_slots",
    "rollup_workers",
    "float_sum_rows",
    "tbl_f2_columns",
    "kll_k_max",
    "scope_spill_blk",
    "shred_groups",
    "drop_events",
];

/// Parses `sift.test_limits` string `'id=value,...'` into `ov[0..count)` (`-1` = unset).
/// Returns `true` on success; on failure populates `err_msg` and optional `err_hint`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_limits_parse(
    newval: *const c_char,
    rows: *const CLimitRow,
    defaults: *const i64,
    count: usize,
    ov: *mut i64,
    err_msg: *mut c_char,
    err_msg_cap: usize,
    err_hint: *mut c_char,
    err_hint_cap: usize,
) -> bool {
    // SAFETY: initializes `ov[0..count)` to -1.
    unsafe {
        for i in 0..count {
            *ov.add(i) = -1;
        }
    }
    let set_fail = |msg: &str, hint: Option<&str>| {
        if !err_msg.is_null() && err_msg_cap > 0 {
            // SAFETY: writable error buffer.
            copy_cstr(
                unsafe { core::slice::from_raw_parts_mut(err_msg, err_msg_cap) },
                msg,
            );
        }
        if !err_hint.is_null() && err_hint_cap > 0 {
            // SAFETY: writable hint buffer.
            let sl = unsafe { core::slice::from_raw_parts_mut(err_hint, err_hint_cap) };
            match hint {
                Some(h) => {
                    copy_cstr(sl, h);
                }
                None => {
                    sl[0] = 0;
                }
            }
        }
        false
    };

    // SAFETY: `newval` is NUL-terminated.
    let input = unsafe { cstr_or_empty(newval) };
    for raw_item in input.split(',') {
        if raw_item.is_empty() {
            continue;
        }
        let item = raw_item.trim_start_matches(' ');
        let Some((raw_k, raw_v)) = item.split_once('=') else {
            return set_fail(
                &format!("invalid item \"{item}\" in sift.test_limits"),
                Some("Use id=value, separated by commas."),
            );
        };
        if raw_k.is_empty() {
            return set_fail(
                &format!("invalid item \"{item}\" in sift.test_limits"),
                Some("Use id=value, separated by commas."),
            );
        }
        let key = raw_k.trim_end_matches(' ');
        let mut found = None;
        for i in 0..count {
            // SAFETY: `rows[i]` is valid.
            let id = unsafe { cstr_or_empty((*rows.add(i)).id) };
            if id == key {
                found = Some(i);
                break;
            }
        }
        let Some(idx) = found else {
            return set_fail(
                &format!("unknown limit \"{key}\" in sift.test_limits"),
                Some("The ids are the first column of SIFT_LIMITS in src/core/limits.h."),
            );
        };
        // SAFETY: `rows[idx]` and `defaults[idx]` are valid.
        let (hooked, def) = unsafe { ((*rows.add(idx)).hooked, *defaults.add(idx)) };
        if !hooked {
            return set_fail(
                &format!(
                    "limit \"{key}\" cannot be lowered by sift.test_limits: no code reads it through sift_limit() yet"
                ),
                Some("Wire the site and set hooked to 1 in its row of src/core/limits.h."),
            );
        }
        let v_trimmed = raw_v.trim();
        let Ok(v) = v_trimmed.parse::<i64>() else {
            return set_fail(
                &format!("invalid value \"{raw_v}\" for limit \"{key}\""),
                Some(&format!(
                    "A value is a number from 0 to the default, {def}."
                )),
            );
        };
        if v < 0 || v > def {
            return set_fail(
                &format!("invalid value \"{raw_v}\" for limit \"{key}\""),
                Some(&format!(
                    "A value is a number from 0 to the default, {def}."
                )),
            );
        }
        if v == 0 && MUST_BE_POSITIVE.contains(&key) {
            return set_fail(&format!("limit \"{key}\" must be positive"), None);
        }
        // SAFETY: `idx < count`.
        unsafe { *ov.add(idx) = v };
    }
    true
}

/// Applies parsed limit overrides into `eff[0..count)`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_limits_assign(
    ov: *const i64,
    defaults: *const i64,
    eff: *mut i64,
    count: usize,
) {
    for i in 0..count {
        // SAFETY: all arrays have length `count`.
        unsafe {
            let v = *ov.add(i);
            *eff.add(i) = if v >= 0 { v } else { *defaults.add(i) };
        }
    }
}

/* ---- memcensus.c (under SIFT_TESTING) ---- */

const CENSUS_CTX: usize = 8;
const CENSUS_QUERY: usize = 96;

#[derive(Clone, Copy, Default)]
struct Mark {
    anon_kb: i64,
    hwm_kb: i64,
    top: usize,
    kept: usize,
    cache: usize,
    at: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CCtxSum {
    pub name: *const c_char,
    pub n: i32,
    pub bytes: usize,
}

struct CensusState {
    depth: i32,
    start: Mark,
    last: Mark,
    have_last: bool,
    max_anon_kb: i64,
    max_hwm_kb: i64,
    statements: i64,
    dbname: String,
}

impl CensusState {
    const fn new() -> Self {
        Self {
            depth: 0,
            start: Mark {
                anon_kb: 0,
                hwm_kb: 0,
                top: 0,
                kept: 0,
                cache: 0,
                at: 0,
            },
            last: Mark {
                anon_kb: 0,
                hwm_kb: 0,
                top: 0,
                kept: 0,
                cache: 0,
                at: 0,
            },
            have_last: false,
            max_anon_kb: 0,
            max_hwm_kb: 0,
            statements: 0,
            dbname: String::new(),
        }
    }
}

thread_local! {
    static CENSUS: RefCell<CensusState> = const { RefCell::new(CensusState::new()) };
}

fn read_anon_kb() -> i64 {
    #[cfg(target_os = "linux")]
    {
        let Ok(text) = std::fs::read_to_string("/proc/self/statm") else {
            return 0;
        };
        let mut it = text.split_whitespace();
        let _size: i64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let resident: i64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let shared: i64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        (resident - shared) * 4
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

fn take_mark(fill_db: bool) -> (Mark, i32, Option<String>) {
    let mut hwm = 0i64;
    let mut top = 0usize;
    let mut kept = 0usize;
    let mut cache = 0usize;
    let mut pid = 0i32;
    let mut db_ptr: *const c_char = core::ptr::null();
    // SAFETY: reads PG MemoryContext sizes, getrusage, PID, and optional DB name.
    unsafe {
        sift_r3_host_census_sample(
            &mut hwm,
            &mut top,
            &mut kept,
            &mut cache,
            &mut pid,
            if fill_db {
                &mut db_ptr
            } else {
                core::ptr::null_mut()
            },
        );
    }
    let db = if !db_ptr.is_null() {
        // SAFETY: `db_ptr` is NUL-terminated.
        Some(unsafe { cstr_or_empty(db_ptr) }.to_owned())
    } else {
        None
    };
    let mark = Mark {
        anon_kb: read_anon_kb(),
        hwm_kb: hwm,
        top,
        kept,
        cache,
        // SAFETY: `GetCurrentTimestamp` is infallible.
        at: unsafe { sift_r3_host_now_us() },
    };
    (mark, pid, db)
}

fn emit_census_line(
    kind: &str,
    pid: i32,
    dbname: &str,
    from: Mark,
    now: Mark,
    query: Option<&str>,
) {
    let mut sums = [CCtxSum {
        name: core::ptr::null(),
        n: 0,
        bytes: 0,
    }; CENSUS_CTX * 8];
    let mut nsums = 0i32;
    let mut sift_bytes = 0usize;
    // SAFETY: walks PG TopMemoryContext tree for `sift*` contexts.
    unsafe {
        sift_r3_host_census_collect_sift_ctxs(
            sums.as_mut_ptr(),
            (CENSUS_CTX * 8) as i32,
            &mut nsums,
            &mut sift_bytes,
        );
    }
    let count = (nsums.max(0) as usize).min(sums.len());
    sums[..count].sort_by_key(|a| core::cmp::Reverse(a.bytes));

    let d_top = (now.top as isize - from.top as isize) / 1024;
    let d_kept = (now.kept as isize - from.kept as isize) / 1024;
    let d_cache = (now.cache as isize - from.cache as isize) / 1024;
    let mut line = format!(
        "SIFTMEM {kind} pid={pid} db={dbname} ms={} anon_kb={} d_anon_kb={} d_hwm_kb={} top_kb={} d_top_kb={d_top} kept_kb={} d_kept_kb={d_kept} cache_kb={} d_cache_kb={d_cache} sift_kb={} ctx=",
        (now.at - from.at) / 1000,
        now.anon_kb,
        now.anon_kb - from.anon_kb,
        now.hwm_kb - from.hwm_kb,
        now.top / 1024,
        now.kept / 1024,
        now.cache / 1024,
        sift_bytes / 1024,
    );
    if count == 0 {
        line.push('-');
    } else {
        for (i, item) in sums.iter().enumerate().take(count.min(CENSUS_CTX)) {
            if i > 0 {
                line.push(',');
            }
            // SAFETY: `item.name` is a PG MemoryContext name string.
            let cname = unsafe { cstr_or_empty(item.name) };
            for ch in cname.chars() {
                line.push(if ch.is_ascii_alphanumeric() { ch } else { '_' });
            }
            line.push_str(&format!(":{}:{}", item.n, item.bytes / 1024));
        }
    }
    if let Some(mut q) = query {
        line.push_str(" q=\"");
        loop {
            q = q.trim_start();
            if let Some(rest) = q.strip_prefix("--") {
                q = match rest.find('\n') {
                    Some(pos) => &rest[pos + 1..],
                    None => "",
                };
            } else {
                break;
            }
        }
        for ch in q.chars().take(CENSUS_QUERY) {
            line.push(if ch.is_whitespace() || ch == '"' {
                ' '
            } else {
                ch
            });
        }
        line.push('"');
    }
    let mut cbuf: [c_char; 1024] = [0; 1024];
    copy_cstr(&mut cbuf, &line);
    // SAFETY: logs to PostgreSQL server log only.
    unsafe { sift_r3_host_census_log(cbuf.as_ptr()) };
}

/// Called from C ExecutorRun / ProcessUtility hooks before statement.
pub(crate) extern "C" fn sift_rs_r3_census_stmt_begin() {
    // SAFETY: reads `census_kb`.
    let threshold = unsafe { sift_r3_host_census_kb() };
    let need_start = CENSUS.with(|c| {
        let mut s = c.borrow_mut();
        let d = s.depth;
        s.depth += 1;
        if d == 0 && threshold >= 0 {
            Some((s.dbname.is_empty(), !s.have_last))
        } else {
            None
        }
    });
    let Some((need_db, need_last)) = need_start else {
        return;
    };
    let (mark, _pid, db_opt) = take_mark(need_db);
    CENSUS.with(|c| {
        let mut s = c.borrow_mut();
        if let Some(db) = db_opt {
            s.dbname = db;
        }
        if need_last {
            s.last = mark;
            s.have_last = true;
        }
        s.start = s.last;
        s.start.anon_kb = mark.anon_kb;
        s.start.hwm_kb = mark.hwm_kb;
        s.start.at = mark.at;
    });
}

/// Called from C ExecutorRun / ProcessUtility catch path.
pub(crate) extern "C" fn sift_rs_r3_census_stmt_abort() {
    CENSUS.with(|c| c.borrow_mut().depth -= 1);
}

/// Called from C ExecutorRun / ProcessUtility hooks after statement.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_census_stmt_end(query: *const c_char) {
    // SAFETY: reads `census_kb`.
    let threshold = unsafe { sift_r3_host_census_kb() };
    let do_end = CENSUS.with(|c| {
        let mut s = c.borrow_mut();
        s.depth -= 1;
        s.depth == 0 && threshold >= 0
    });
    if !do_end {
        return;
    }
    let (now, pid, _) = take_mark(false);
    let log_info = CENSUS.with(|c| {
        let mut s = c.borrow_mut();
        let start = s.start;
        s.last = now;
        s.statements += 1;
        s.max_anon_kb = s.max_anon_kb.max(now.anon_kb);
        s.max_hwm_kb = s.max_hwm_kb.max(now.hwm_kb);
        let growth = (now.anon_kb - start.anon_kb)
            .max(((now.kept as isize - start.kept as isize) / 1024) as i64);
        if growth >= i64::from(threshold) {
            Some((start, s.dbname.clone()))
        } else {
            None
        }
    });
    if let Some((start, dbname)) = log_info {
        let q = if query.is_null() {
            None
        } else {
            // SAFETY: `query` is NUL-terminated.
            Some(unsafe { cstr_or_empty(query) })
        };
        emit_census_line("stmt", pid, &dbname, start, now, q);
    }
}

/// Called from C `on_proc_exit` callback.
pub(crate) extern "C" fn sift_rs_r3_census_at_exit(has_top_mcxt: bool) {
    // SAFETY: reads `census_kb`.
    if unsafe { sift_r3_host_census_kb() } < 0 || !has_top_mcxt {
        return;
    }
    let (now, pid, _) = take_mark(false);
    let (dbname, stmts, max_anon, max_hwm) = CENSUS.with(|c| {
        let s = c.borrow();
        (s.dbname.clone(), s.statements, s.max_anon_kb, s.max_hwm_kb)
    });
    emit_census_line("exit", pid, &dbname, now, now, None);
    let peak_line = format!(
        "SIFTMEM exit_peak pid={pid} db={dbname} statements={stmts} max_anon_kb={max_anon} max_hwm_kb={max_hwm}"
    );
    let mut cbuf: [c_char; 512] = [0; 512];
    copy_cstr(&mut cbuf, &peak_line);
    // SAFETY: logs peak line to server log only.
    unsafe { sift_r3_host_census_log(cbuf.as_ptr()) };
}
