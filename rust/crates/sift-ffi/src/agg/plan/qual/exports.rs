//! Direct `#[unsafe(no_mangle)] extern "C"` exports for `qual` and `qual_jsonb`
//! symbols (eliminating C wrapper boilerplate from `agg_plan_leaf_ast.c`).

use core::ffi::{c_char, c_int, c_void};

use crate::agg::plan::qual::{batch as s1_qual, jsonb as s1_qual_jsonb};
use crate::agg::plan::s1::host::{S1Io, s1_pg_call};

#[inline]
pub(crate) fn p2u(p: *const c_void) -> u64 {
    p as usize as u64
}

#[inline]
unsafe fn call_q(entry: u32, a: [u64; 6], i0: i64, i1: i64) -> [u64; 4] {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call([0u64; 4], || {
            let mut io = S1Io {
                a,
                i: [i0, i1, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            s1_qual::dispatch(entry, &mut io)?;
            Ok(io.out)
        })
    }
}

#[inline]
unsafe fn call_jb(entry: u32, a: [u64; 6], i0: i64) -> [u64; 4] {
    // SAFETY: caller is a PG C entrypoint.
    unsafe {
        s1_pg_call([0u64; 4], || {
            let mut io = S1Io {
                a,
                i: [i0, 0, 0, 0],
                f: [0.0; 4],
                out: [0; 4],
            };
            s1_qual_jsonb::dispatch(entry, &mut io)?;
            Ok(io.out)
        })
    }
}

// ---- qual (entries 90..116) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgqual_plan_ok(
    root: *mut c_void,
    inp: *const c_void,
    clause: *const c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(90, [p2u(root), p2u(inp), p2u(clause), 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pgqual_prepare(
    cx: *mut c_void,
    ps: *mut c_void,
    quals: *const c_void,
    ordered: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            91,
            [p2u(cx), p2u(ps), p2u(quals), 0, 0, 0],
            i64::from(ordered),
            0,
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_plan_stage(
    root: *mut c_void,
    inp: *const c_void,
    clause: *const c_void,
) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(94, [p2u(root), p2u(inp), p2u(clause), 0, 0, 0], 0, 0)[0] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_plan_ok(
    root: *mut c_void,
    inp: *const c_void,
    clause: *const c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(95, [p2u(root), p2u(inp), p2u(clause), 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_step(clause: *const c_void) -> i64 {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(96, [p2u(clause), 0, 0, 0, 0, 0], 0, 0)[0] as i64 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_clause_stage(
    inp: *const c_void,
    clause: *const c_void,
) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(97, [p2u(inp), p2u(clause), 0, 0, 0, 0], 0, 0)[0] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_vx_stable(inp: *const c_void, quals: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(98, [p2u(inp), p2u(quals), 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_runs_pg(inp: *const c_void, clause: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(99, [p2u(inp), p2u(clause), 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_pg_clauses(
    ix: *const c_void,
    vqual: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(100, [p2u(ix), p2u(vqual), 0, 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_open(
    cx: *mut c_void,
    q: *const c_void,
    inp: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const c_void,
    ord: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            101,
            [p2u(cx), p2u(q), p2u(inp), p2u(col), p2u(arg), p2u(ex)],
            i64::from(ord),
            0,
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_uncast(quals: *const c_void) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(102, [p2u(quals), 0, 0, 0, 0, 0], 0, 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_open_uncast(
    cx: *mut c_void,
    q: *const c_void,
    inp: *const c_void,
    col: *const c_void,
    arg: *mut c_void,
    ex: *const c_void,
    ord: bool,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            103,
            [p2u(cx), p2u(q), p2u(inp), p2u(col), p2u(arg), p2u(ex)],
            i64::from(ord),
            0,
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_filter(bq: *mut c_void, bs: *mut c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_q(104, [p2u(bq), p2u(bs), 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_limit_text_pruning(
    bq: *mut c_void,
    safe_prefix: c_int,
    nquals: c_int,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_q(
            105,
            [p2u(bq), 0, 0, 0, 0, 0],
            i64::from(safe_prefix),
            i64::from(nquals),
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_bq_text(
    bq: *const c_void,
    next: *mut c_int,
    attno: *mut i16,
) -> *const c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            106,
            [p2u(bq), p2u(next.cast()), p2u(attno.cast()), 0, 0, 0],
            0,
            0,
        )[0] as usize as *const c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_private_strategy(opno: u32, opfamily: u32) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            107,
            [u64::from(opno), u64::from(opfamily), 0, 0, 0, 0],
            0,
            0,
        )[0] as c_int
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_like_exact(pattern: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_q(108, [p2u(pattern), 0, 0, 0, 0, 0], 0, 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_scankeys(
    ps: *mut c_void,
    jsonqual: *mut c_void,
    index: *mut c_void,
    quals: *mut c_void,
    extra: c_int,
    keys: *mut *mut c_void,
    nkeys: *mut c_int,
    rtkeys: *mut *mut c_void,
    nrt: *mut c_int,
) {
    let outp = [
        p2u(keys.cast()),
        p2u(nkeys.cast()),
        p2u(rtkeys.cast()),
        p2u(nrt.cast()),
    ];
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_q(
            109,
            [
                p2u(ps),
                p2u(jsonqual),
                p2u(index),
                p2u(quals),
                outp.as_ptr() as usize as u64,
                0,
            ],
            i64::from(extra),
            0,
        )
    };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_eval_null_test(
    guard: *const c_void,
    params: *mut c_void,
    result: *mut bool,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*result`.
    let out = unsafe { call_q(110, [p2u(guard), p2u(params), 0, 0, 0, 0], 0, 0) };
    if out[0] != 0 && !result.is_null() {
        // SAFETY: caller provides writable `result`.
        unsafe { *result = out[1] != 0 };
    }
    out[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_optional_param(
    clause: *const c_void,
    guard_out: *mut *mut c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*guard_out`.
    let out = unsafe { call_q(111, [p2u(clause), 0, 0, 0, 0, 0], 0, 0) };
    if out[0] != 0 && !guard_out.is_null() {
        // SAFETY: caller provides writable `guard_out`.
        unsafe { *guard_out = out[1] as usize as *mut c_void };
    }
    out[0] as usize as *mut c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_plan_optional(
    spec: *const c_void,
    index: *mut c_void,
    iq_out: *mut *mut c_void,
    vq_out: *mut *mut c_void,
    pn_out: *mut c_int,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes outputs when true.
    let out = unsafe { call_q(112, [p2u(spec), p2u(index), 0, 0, 0, 0], 0, 0) };
    if out[0] == 0 {
        return false;
    }
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *iq_out = out[1] as usize as *mut c_void;
        *vq_out = out[2] as usize as *mut c_void;
        *pn_out = out[3] as c_int;
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_qual_specialize_optional(
    spec: *mut c_void,
    index: *mut c_void,
    allow_ext_where: bool,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            113,
            [p2u(spec), p2u(index), 0, 0, 0, 0],
            i64::from(allow_ext_where),
            0,
        )[0] != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_split_quals(
    cx: *mut c_void,
    root: *mut c_void,
    quals: *const c_void,
    relid: u32,
    params: *mut c_void,
    inp: *mut c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(
            114,
            [
                p2u(cx),
                p2u(root),
                p2u(quals),
                p2u(params),
                p2u(inp),
                p2u(out),
            ],
            i64::from(relid),
            0,
        )[0] != 0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_split_quals_columns(inp: *mut c_void, sq: *const c_void) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe { call_q(115, [p2u(inp), p2u(sq), 0, 0, 0, 0], 0, 0) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_source_over_quals(
    cx: *mut c_void,
    inner: *mut c_void,
    inp: *const c_void,
    sq: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_q(116, [p2u(cx), p2u(inner), p2u(inp), p2u(sq), 0, 0], 0, 0)[0] as usize as *mut c_void
    }
}

// ---- qual_jsonb (entries 120..138) ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_contains_quals(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(120, [p2u(rel), p2u(clause), 0, 0, 0, 0], 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_payload_member(
    payload: *const c_char,
    len: u32,
    keys: *const c_void,
    cx: *mut c_void,
    out: *mut *const c_char,
    outlen: *mut u32,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes outputs.
    let r = unsafe {
        call_jb(
            121,
            [
                p2u(payload.cast()),
                u64::from(len),
                p2u(keys),
                p2u(cx),
                0,
                0,
            ],
            0,
        )
    };
    // SAFETY: caller provides writable `out` and `outlen`.
    unsafe {
        *out = r[1] as usize as *const c_char;
        *outlen = r[2] as u32;
    }
    r[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rel_leaves(rel: *const c_void) -> *const c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(122, [p2u(rel), 0, 0, 0, 0, 0], 0)[0] as usize as *const c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_doc_att(
    rel: *const c_void,
    e: *const c_void,
    att: *mut c_int,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*att`.
    let r = unsafe { call_jb(123, [p2u(rel), p2u(e), 0, 0, 0, 0], 0) };
    // SAFETY: caller provides writable `att`.
    unsafe { *att = r[1] as c_int };
    r[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_expr_has_jsonb(n: *mut c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(124, [p2u(n), 0, 0, 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_member(
    e: *const c_void,
    as_text: bool,
    doc: *mut *const c_void,
    key: *mut *const c_char,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*doc` and `*key` when true.
    let r = unsafe { call_jb(125, [p2u(e), 0, 0, 0, 0, 0], i64::from(as_text)) };
    if r[0] == 0 {
        return false;
    }
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *doc = r[1] as usize as *const c_void;
        *key = r[2] as usize as *const c_char;
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_doc_chain(
    e: *const c_void,
    path: *mut *mut c_void,
) -> *const c_void {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*path`.
    let r = unsafe { call_jb(126, [p2u(e), 0, 0, 0, 0, 0], 0) };
    // SAFETY: caller provides writable `path`.
    unsafe { *path = r[1] as usize as *mut c_void };
    r[0] as usize as *const c_void
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_qual(
    rel: *const c_void,
    clause: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(127, [p2u(rel), p2u(clause), 0, 0, 0, 0], 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_presence(
    rel: *const c_void,
    clause: *const c_void,
) -> c_int {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(128, [p2u(rel), p2u(clause), 0, 0, 0, 0], 0)[0] as c_int }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_values_exact(rel: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(129, [p2u(rel), 0, 0, 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_group(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(130, [p2u(rel), p2u(e), p2u(out), 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_read(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(131, [p2u(rel), p2u(e), p2u(out), 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_map_member(
    rel: *const c_void,
    e: *const c_void,
    out: *mut c_void,
    path: *mut *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher; writes `*path`.
    let r = unsafe { call_jb(132, [p2u(rel), p2u(e), p2u(out), 0, 0, 0], 0) };
    // SAFETY: caller provides writable `path`.
    unsafe { *path = r[1] as usize as *mut c_void };
    r[0] != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_vars(
    rel: *const c_void,
    e: *const c_void,
    values: bool,
    truth: bool,
    member: *const c_void,
    arg: *mut c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe {
        call_jb(
            133,
            [p2u(rel), p2u(e), p2u(member), p2u(arg), 0, 0],
            i64::from(values) | (i64::from(truth) << 1),
        )[0] as usize as *mut c_void
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_type_col(
    rel: *const c_void,
    v: *const c_void,
    out: *mut c_void,
) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(134, [p2u(rel), p2u(v), p2u(out), 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_type_clash(s: *const c_void) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(135, [p2u(s), 0, 0, 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_text_unambiguous(s: *const c_char) -> bool {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(136, [p2u(s.cast()), 0, 0, 0, 0, 0], 0)[0] != 0 }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_text_qual(
    rel: *const c_void,
    op: *const c_void,
) -> *mut c_void {
    // SAFETY: forwards to guarded Rust dispatcher.
    unsafe { call_jb(137, [p2u(rel), p2u(op), 0, 0, 0, 0], 0)[0] as usize as *mut c_void }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_json_append_scankeys(
    jsonqual: *mut c_void,
    reloid: u32,
    is_table: bool,
    keys: *mut c_void,
    nkeys: *mut c_int,
) {
    // SAFETY: forwards to guarded Rust dispatcher.
    let _ = unsafe {
        call_jb(
            138,
            [
                p2u(jsonqual),
                u64::from(reloid),
                p2u(keys),
                p2u(nkeys.cast()),
                0,
                0,
            ],
            i64::from(is_table),
        )
    };
}
