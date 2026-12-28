use crate::host::f2::{
    sift_rs_f2b_btree_memo_get, sift_rs_f2b_btree_memo_put, sift_rs_f2b_find_dup_hop,
    sift_rs_f2b_select_pair_btree,
};
use crate::host::types::CPairBtreeCand;
use crate::pg_prim::{sift_cpg_pfree, sift_cpg_rel_oid};
use crate::scope::journal::sift_rs_scope_start;
use crate::scope::make::{
    SiftRsScopeJournalMakeArgs, sift_rs_scope_hop_journal, sift_rs_scope_journal_drop_unused,
    sift_rs_scope_journal_index, sift_rs_scope_journal_make,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
use std::collections::HashSet;
const BTREE_MEMO_N: u32 = 8;
pub use crate::abi::consts::SIFT_COL_MAX_COLS;
use crate::abi::consts::SIFT_JOURNAL_DEFER;
use crate::abi::consts::SIFT_JOURNAL_PLAIN;
/// C-ABI mirror of `SiftScopeLeg` (`src/col/pg.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeLegC {
    pub rel: u32,
    pub member: i16,
    pub key: i16,
    pub btree: u32,
    pub _pad0: u32,
    pub pred: *mut sift_abi::PgList,
    pub via_rel: u32,
    pub via_join: i16,
    pub via_member: i16,
    pub via_btree: u32,
    pub _pad1: u32,
    pub via_pred: *mut sift_abi::PgList,
}
use crate::am::relation_access::{
    ACCESS_SHARE_LOCK, NO_LOCK, sift_cpg_table_close, sift_cpg_table_open,
};
use sift_pg_core::abi::SiftColDef;
fn leg_predicate(btree: u32) -> Result<*mut sift_abi::PgList, SiftError> {
    sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        super::ffi::sift_sc_predicate(btree, core::ptr::from_mut(output).cast(), eb)
    })
}
fn time_leaf(defs: &[SiftColDef]) -> c_int {
    defs.iter()
        .position(|d| {
            d.parent < 0
                && d.lane == 0
                && d.flags & SIFT_COLD_DERIVED == 0
                && matches!(
                    d.col_type,
                    SIFT_COLT_DATE | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ
                )
        })
        .map_or(-1, |id| id as c_int)
}
fn btree_memo_slot() -> u32 {
    use core::cell::Cell;
    sift_pg_base::pg_backend_local! {
    static RING: Cell<u32> = const { Cell::new(0) };
    }
    RING.with(|r| {
        let v = r.get();
        r.set(v.wrapping_add(1));
        crate::datum_cache::ring_index(v, c"btree_memo_ring") % BTREE_MEMO_N
    })
}
fn recorded_btree(
    index_oid: u32,
    rel: *mut HostRel,
    member: i16,
    key: i16,
) -> Result<u32, SiftError> {
    unsafe { super::ffi::sift_sc_count_btree() };
    let rel_oid = unsafe { sift_cpg_rel_oid(rel) };
    let cached = sift_rs_f2b_btree_memo_get(index_oid, rel_oid, member, key);
    if cached != 0 {
        return Ok(cached);
    }
    let fc_btree: u64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_a2::find_recorded_btree(
            rel.cast(),
            u64::from(index_oid),
            i64::from(member),
            i64::from(key),
            output,
            eb,
        )
    })?;
    let btree = fc_btree as u32;
    if btree == 0 {
        return Ok(0);
    }
    let mut mc_index_hash: u32 = Default::default();
    let mc_btree_hash: u32 =
        sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
            super::ffi::sift_sc_memo_hashes(index_oid, btree, &mut mc_index_hash, output, eb)
        })?;
    sift_rs_f2b_btree_memo_put(
        btree_memo_slot(),
        index_oid,
        mc_index_hash,
        mc_btree_hash,
        rel_oid,
        member,
        key,
        btree,
    );
    Ok(btree)
}
fn pair_index(
    rel: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    path: c_int,
    member: i16,
    key: i16,
) -> Result<u32, SiftError> {
    let mut cc_candidates = core::ptr::null_mut();
    let mut cc_count: u64 = Default::default();
    let cc_named: bool = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_a2::pair_btree_cands(super::host_a2::PairBtreeCandsArgs {
            arg_rel: rel.cast(),
            arg_spec: spec.cast_mut().cast(),
            arg_hop: i64::from(path),
            arg_member: i64::from(member),
            arg_key: i64::from(key),
            out_candidates: &mut cc_candidates,
            out_count: &mut cc_count,
            out_named: output,
            eb,
        })
    })?;
    let cands_ptr = cc_candidates.cast::<CPairBtreeCand>().cast_const();
    let n = cc_count as u32;
    let want_named = cc_named;
    let mut chosen = 0u32;
    let rc = unsafe { sift_rs_f2b_select_pair_btree(cands_ptr, n, want_named, &mut chosen) };
    if !cands_ptr.is_null() {
        unsafe { sift_cpg_pfree(cands_ptr.cast_mut().cast()) };
    }
    if rc == 0 {
        return Ok(chosen);
    }
    unsafe {
        sift_pg_base::host_result!(super::host_a2::pair_btree_err(
            spec.cast_mut().cast(),
            i64::from(path),
            i64::from(rc)
        ))
    }?;
    Ok(0)
}
fn open_path(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    path: i32,
) -> Result<(*mut c_void, [i16; 2]), SiftError> {
    let (mut rel, mut a, mut b) = (ptr::null_mut(), 0, 0);
    crate::guard::call_host(|eb| unsafe {
        if path == 0 {
            super::declaration::scope_relation_rs(heap, index, spec, &mut rel, &mut a, &mut b, eb)
        } else {
            match super::declaration::open_table_and_cols(heap, spec, i64::from(path), eb) {
                Ok(cols) => {
                    (rel, a, b) = cols;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        }
    })?;
    Ok((rel.cast(), [a, b]))
}
fn path_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    path: c_int,
    rel_out: &mut *mut c_void,
    a_out: &mut i16,
    b_out: &mut i16,
) -> Result<u32, SiftError> {
    unsafe {
        let mc_has_heap = crate::am::relation_access::cm_rel_info(index).heap_oid != 0;
        if !mc_has_heap {
            *rel_out = ptr::null_mut();
            if path != 0 {
                return Ok(0);
            }
            let mut tc_relation = core::ptr::null_mut();
            let mut tc_a: i64 = Default::default();
            let mut tc_b: i64 = Default::default();
            let tc_btree: u64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
                super::host_a2::table_pairs_btree(
                    heap.cast(),
                    spec.cast_mut().cast(),
                    &mut tc_relation,
                    &mut tc_a,
                    &mut tc_b,
                    output,
                    eb,
                )
            })?;
            *rel_out = tc_relation;
            *a_out = tc_a as i16;
            *b_out = tc_b as i16;
            return Ok(tc_btree as u32);
        }
        let (rel, [a, b]) = open_path(heap, index, spec, path)?;
        *rel_out = rel;
        *a_out = a;
        *b_out = b;
        let idx_oid = sift_cpg_rel_oid(index);
        let bt = recorded_btree(idx_oid, (*rel_out).cast(), *a_out, *b_out)?;
        if bt == 0 {
            sift_pg_base::host_result!(super::host_a2::no_recorded_err(
                index.cast(),
                spec.cast_mut().cast(),
                i64::from(path)
            ))?;
        }
        Ok(bt)
    }
}
#[derive(Debug)]
pub struct SiftRsScopePathIndexArgs {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub spec: *const sift_abi::handles::SiftAggSpec,
    pub path: c_int,
    pub rel_out: *mut *mut HostRel,
    pub a_out: *mut i16,
    pub b_out: *mut i16,
    pub bt_out: *mut u32,
}
pub unsafe fn sift_rs_scope_path_index(
    SiftRsScopePathIndexArgs {
        heap,
        index,
        spec,
        path,
        rel_out,
        a_out,
        b_out,
        bt_out,
    }: SiftRsScopePathIndexArgs,
) -> Result<(), SiftError> {
    let (mut rel, mut a, mut b) = (ptr::null_mut(), 0i16, 0i16);
    let bt = path_index(heap, index, spec, path, &mut rel, &mut a, &mut b)?;
    unsafe {
        *rel_out = rel.cast();
        *a_out = a;
        *b_out = b;
        *bt_out = bt;
    }
    Ok(())
}
struct JournalNeed {
    spec: *const c_void,
    rel: *mut HostRel,
    rel_oid: u32,
    hop: c_int,
    member: i16,
    key: i16,
    btree: u32,
}
fn push_unique(v: &mut Vec<u32>, oid: u32) {
    if oid != 0 && !v.contains(&oid) {
        v.push(oid);
    }
}
pub unsafe fn sift_rs_scope_resolve(
    heap: *mut HostRel,
    index: *mut HostRel,
    sticky: bool,
    make: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut pc_count: i64 = Default::default();
        let mut pc_owner: u64 = Default::default();
        let pc_columnar: bool = sift_pg_base::guard::host_out(Default::default(), |output, eb| {
            super::host_a3::resolve_precheck(
                heap.cast(),
                index,
                sticky,
                &mut pc_count,
                &mut pc_owner,
                output,
                eb,
            )
        })?;
        let nscopes = pc_count as usize;
        let owner = pc_owner as u32;
        let is_col = pc_columnar;
        let mut keep: Vec<u32> = Vec::new();
        let mut needs: Vec<JournalNeed> = Vec::new();
        let mut opened: Vec<*mut c_void> = Vec::new();
        let mut ks_list = core::ptr::null_mut();
        let work_res = (|| -> Result<(), SiftError> {
            for i in 0..nscopes {
                let (spec, joined) = spec_at(index, i as i32)?;
                let npath: usize = if joined { 3 } else { 1 };
                let mut rels = [ptr::null_mut(); 3];
                let mut atts = [[0i16; 2]; 3];
                let mut btrees = [0u32; 3];
                for h in 0..npath {
                    (rels[h], atts[h]) = open_path(heap, index, spec.cast(), h as i32)?;
                    opened.push(rels[h]);
                }
                if npath == 3 {
                    let dup = sift_rs_f2b_find_dup_hop(
                        sift_cpg_rel_oid(rels[0].cast()),
                        atts[0][0],
                        atts[0][1],
                        sift_cpg_rel_oid(rels[1].cast()),
                        atts[1][0],
                        atts[1][1],
                        sift_cpg_rel_oid(rels[2].cast()),
                        atts[2][0],
                        atts[2][1],
                    );
                    if dup >= 0 {
                        host_result!(super::host_a3::check_dup_hop_err(spec, i64::from(dup)))?;
                    }
                    host_result!(super::host_a2::check_join_types(spec.cast(), &rels, &atts))?;
                }
                if !sticky {
                    for h in 0..npath {
                        host_result!(super::host_a2::check_readable_notice(
                            spec,
                            rels[h].cast(),
                            h as i64,
                            i64::from(atts[h][0]),
                            i64::from(atts[h][1])
                        ))?;
                    }
                }
                for h in 0..npath {
                    let rec = recorded_btree(owner, rels[h].cast(), atts[h][0], atts[h][1])?;
                    let mut bt = rec;
                    let has_named = !super::declaration::read_spec(spec.cast(), h as i64)
                        .index_name
                        .is_null();
                    if bt != 0 && has_named {
                        let named_bt = pair_index(
                            rels[h].cast(),
                            spec.cast(),
                            h as c_int,
                            atts[h][0],
                            atts[h][1],
                        )?;
                        if named_bt != bt {
                            host_result!(super::host_a2::choose_err_or_notice(
                                spec,
                                h as i64,
                                ptr::null_mut(),
                                u64::from(bt),
                                1
                            ))?;
                        }
                    }
                    if bt == 0 {
                        bt = pair_index(
                            rels[h].cast(),
                            spec.cast(),
                            h as c_int,
                            atts[h][0],
                            atts[h][1],
                        )?;
                        if bt == 0 {
                            host_result!(super::host_a2::choose_err_or_notice(
                                spec,
                                h as i64,
                                ptr::null_mut(),
                                0,
                                2
                            ))?;
                        }
                    }
                    if !sticky || rec == 0 {
                        host_result!(super::host_a2::choose_err_or_notice(
                            spec,
                            h as i64,
                            rels[h].cast(),
                            u64::from(bt),
                            0
                        ))?;
                    }
                    btrees[h] = bt;
                    if !sticky {
                        host_result!(super::host_a2::check_predicate(spec, rels[h], bt))?;
                    }
                    push_unique(&mut keep, bt);
                }
                host_result!(super::ffi::sift_sc_needs(
                    ks_list,
                    rels[0].cast(),
                    atts[0][0],
                    atts[0][1],
                    &mut ks_list
                ))?;
                for h in 0..npath {
                    let mut joid = 0u32;
                    crate::guard::call_host(|heb| {
                        if joined {
                            sift_rs_scope_hop_journal(
                                rels[h].cast(),
                                h as c_int,
                                atts[h][0],
                                atts[h][1],
                                btrees[h],
                                &mut joid,
                                heb,
                            )
                        } else {
                            crate::guard::run_ffi(heb, || {
                                sift_rs_scope_journal_index(
                                    rels[h].cast(),
                                    atts[h][0],
                                    atts[h][1],
                                    btrees[h],
                                    &mut joid,
                                )
                            })
                        }
                    })?;
                    if joid != 0 {
                        push_unique(&mut keep, joid);
                    } else {
                        needs.push(JournalNeed {
                            spec,
                            rel: rels[h].cast(),
                            rel_oid: sift_cpg_rel_oid(rels[h].cast()),
                            hop: h as c_int,
                            member: atts[h][usize::from(h == 2)],
                            key: atts[h][usize::from(h != 2)],
                            btree: btrees[h],
                        });
                    }
                }
            }
            host_result!(super::ffi::sift_sc_ensure(ks_list, index))?;
            if make != SIFT_JOURNAL_DEFER {
                sift_host::sort::sort_by_key(&mut needs[..], |n| n.rel_oid);
                for n in &needs {
                    let mut joid = 0u32;
                    sift_rs_scope_journal_make(SiftRsScopeJournalMakeArgs {
                        spec: n.spec.cast(),
                        rel: n.rel,
                        hop: n.hop,
                        member: n.member,
                        key: n.key,
                        btree: n.btree,
                        make,
                        out_oid: &mut joid,
                    })?;
                    push_unique(&mut keep, joid);
                }
            }
            Ok(())
        })();
        for r in opened {
            sift_cpg_table_close(r.cast(), NO_LOCK);
        }
        work_res?;
        host_result!(super::host_a3::sync_edges(
            index,
            keep.as_ptr().cast_mut().cast(),
            keep.len() as u64
        ))?;
        if nscopes > 0 && !sticky && is_col {
            host_result!(super::host_a3::record_limits(index))?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_scope_alter(
    heap: *mut HostRel,
    index: *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        let mut has_stamp = false;
        unsafe { sift_rs_scope_stamp_key(index, &mut has_stamp) }?;
        if has_stamp {
            unsafe { host_result!(super::host_a3::alter_check_major(index)) }?;
        }
        unsafe { sift_rs_scope_resolve(heap, index, true, SIFT_JOURNAL_PLAIN) }?;
        unsafe { sift_rs_scope_journal_drop_unused() }?;
        unsafe { sift_rs_scope_start(index, false) }
    };
    unsafe { crate::guard::run_ffi(eb, _f) }
}
pub unsafe fn sift_rs_scope_time_leaf(
    defs: *const SiftColDef,
    n: c_int,
    out: *mut c_int,
) -> Result<(), SiftError> {
    let cols = unsafe { crate::guard::opt_slice(defs.cast::<SiftColDef>(), n.max(0) as usize) };
    unsafe { *out = time_leaf(cols) };
    Ok(())
}
pub(super) fn specs_count(index: *mut HostRel) -> Result<c_int, SiftError> {
    sift_pg_base::guard::host_out(0, |output, eb| unsafe {
        super::ffi::sift_sc_spec(index, -1, output, &mut ptr::null_mut(), eb)
    })
}
fn spec_at(index: *mut HostRel, scope: i32) -> Result<(*mut c_void, bool), SiftError> {
    let spec = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        super::ffi::sift_sc_spec(index, scope, &mut 0, output, eb)
    })?;
    let joined =
        !spec.is_null() && unsafe { super::declaration::read_spec(spec.cast(), 0) }.has_joined;
    Ok((spec.cast(), joined))
}
pub unsafe fn sift_rs_scope_coded(index: *mut HostRel, out: &mut bool) -> Result<(), SiftError> {
    let n = specs_count(index)? as usize;
    let mut coded = false;
    for c in 0..n {
        let mut tc_key_text: bool = Default::default();
        let tc_member_text: bool =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::host_a3::scope_text_columns(index, c as i64, &mut tc_key_text, output, eb)
            })?;
        if tc_key_text || tc_member_text {
            coded = true;
            break;
        }
    }
    *out = coded;
    Ok(())
}
pub unsafe fn sift_rs_scope_stamp_key_of(
    index: *mut HostRel,
    ord: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    let c_stamp: bool = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_a3::stamp_key_of(index, i64::from(ord), output, eb)
    })?;
    unsafe { *out = c_stamp };
    Ok(())
}
pub unsafe fn sift_rs_scope_stamp_key(
    index: *mut HostRel,
    out: *mut bool,
) -> Result<(), SiftError> {
    let n = specs_count(index)?;
    let mut any = false;
    for ord in 0..n {
        let c_stamp: bool =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::host_a3::stamp_key_of(index, i64::from(ord), output, eb)
            })?;
        if c_stamp {
            any = true;
            break;
        }
    }
    unsafe { *out = any };
    Ok(())
}
#[derive(Debug)]
pub struct SiftRsScopeLeavesArgs<'a0, 'a1> {
    pub index: *mut HostRel,
    pub defs: *mut SiftColDef,
    pub n_in: c_int,
    pub max: c_int,
    pub leaf: *mut c_int,
    pub nscope_out: &'a0 mut c_int,
    pub kept_flat: *mut bool,
    pub out_n: &'a1 mut c_int,
    pub eb: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_scope_leaves(
    SiftRsScopeLeavesArgs {
        index,
        defs,
        n_in,
        max,
        leaf,
        nscope_out,
        kept_flat,
        out_n,
        eb,
    }: SiftRsScopeLeavesArgs<'_, '_>,
) -> SiftStatus {
    let _f = || {
        *nscope_out = 0;
        let nsp = specs_count(index)?;
        let lim = max.min(SIFT_COL_MAX_COLS as c_int);
        if nsp > 0 && n_in + nsp > lim {
            unsafe { host_result!(super::host_a3::check_max_cols_err(i64::from(lim))) }?;
        }
        let first = n_in;
        let mut n = n_in;
        for c in 0..nsp {
            unsafe {
                sift_pg_base::host_result!(super::host_a3::init_scope_leaf(
                    index,
                    defs,
                    i64::from(c),
                    i64::from(n)
                ))
            }?;
            unsafe { *leaf.add(c as usize) = n };
            n += 1;
        }
        *nscope_out = nsp;
        let cols = unsafe { crate::guard::opt_slice(defs.cast::<SiftColDef>(), n as usize) };
        let time = time_leaf(&cols[..first as usize]);
        for c in 0..(nsp as usize) {
            let mut kc_has_cols: bool = Default::default();
            let mut kc_attrs = core::ptr::null_mut();
            let kc_count: u64 =
                sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                    super::host_a3::scope_kept_data(
                        index,
                        c as i64,
                        &mut kc_has_cols,
                        &mut kc_attrs,
                        output,
                        &mut *eb,
                    )
                })?;
            let row = unsafe {
                core::slice::from_raw_parts_mut(kept_flat.add(c * SIFT_COL_MAX_COLS), cols.len())
            };
            if !kc_has_cols {
                row.fill(true);
            } else {
                let natt = kc_count as usize;
                let att_ptr = kc_attrs.cast::<i16>();
                let mut atts: HashSet<i16> = HashSet::new();
                if natt > 0 && !att_ptr.is_null() {
                    for k in 0..natt {
                        atts.insert(unsafe { *att_ptr.add(k) });
                    }
                    unsafe { sift_cpg_pfree(att_ptr.cast()) };
                }
                let own = unsafe { *leaf.add(c) };
                for (id, (keep, col)) in row.iter_mut().zip(cols).enumerate() {
                    *keep = if col.flags & SIFT_COLD_SCOPE != 0 {
                        id as c_int == own
                    } else {
                        id as c_int == time || atts.contains(&col.attno)
                    };
                }
            }
        }
        *out_n = n;
        Ok(())
    };
    unsafe { crate::guard::run_ffi(eb, _f) }
}
pub unsafe fn sift_rs_scope_pairs_multiset(
    index: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    out: *mut bool,
) -> Result<(), SiftError> {
    let mc_has_heap = unsafe { crate::am::relation_access::cm_rel_info(index) }.heap_oid != 0;
    let mc_joined = unsafe { super::declaration::read_spec(spec, 0) }.has_joined;
    if mc_joined {
        unsafe { *out = false };
        return Ok(());
    }
    if !mc_has_heap {
        let mut tc_relation = core::ptr::null_mut();
        let tc_btree: u64 =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::host_a2::table_pairs_btree(
                    index.cast(),
                    spec.cast_mut().cast(),
                    &mut tc_relation,
                    &mut Default::default(),
                    &mut Default::default(),
                    output,
                    eb,
                )
            })?;
        if !tc_relation.is_null() {
            unsafe { sift_cpg_table_close(tc_relation.cast(), NO_LOCK) };
        }
        unsafe { *out = tc_btree == 0 };
        return Ok(());
    }
    let mut pc_relation = core::ptr::null_mut();
    let mut pc_member: i64 = Default::default();
    let pc_key: i64 = sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
        super::host_a3::pairs_multiset_index(
            index,
            spec.cast_mut().cast(),
            &mut pc_relation,
            &mut pc_member,
            output,
            eb,
        )
    })?;
    let rel = pc_relation;
    let a = pc_member as i16;
    let b = pc_key as i16;
    let bt = recorded_btree(unsafe { sift_cpg_rel_oid(index) }, rel.cast(), a, b);
    unsafe { sift_cpg_table_close(rel.cast(), NO_LOCK) };
    let bt = bt?;
    let mut uniq = false;
    if bt != 0 {
        let uc_unique: bool =
            sift_pg_base::guard::host_out(Default::default(), |output, eb| unsafe {
                super::host_a3::btree_unique(u64::from(bt), output, eb)
            })?;
        uniq = uc_unique;
    }
    unsafe { *out = bt == 0 || !uniq };
    Ok(())
}
pub unsafe fn sift_rs_scope_legs_find(
    index: *mut HostRel,
    scope: c_int,
    legs: *mut SiftScopeLegC,
    out_n: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let (spec, joined) = spec_at(index, scope)?;
        let is_idx = crate::am::relation_access::cm_rel_info(index).heap_oid != 0;
        let fact_oid = super::tramps::sift_scope_fact_oid(index.cast());
        let heap = sift_pg_base::guard::host_out(ptr::null_mut(), |output, err| {
            sift_cpg_table_open(fact_oid, ACCESS_SHARE_LOCK, output, err)
        })?;
        let work = (|| -> Result<c_int, SiftError> {
            if !is_idx && joined {
                return Ok(0);
            }
            let l0 = &mut *legs;
            let mut rel = ptr::null_mut();
            let bt0 = path_index(
                heap,
                index,
                spec.cast(),
                0,
                &mut rel,
                &mut l0.member,
                &mut l0.key,
            )?;
            l0.btree = bt0;
            if bt0 == 0 {
                return Ok(0);
            }
            l0.rel = sift_cpg_rel_oid(rel.cast());
            l0.pred = leg_predicate(bt0)?;
            l0.via_rel = 0;
            sift_cpg_table_close(rel.cast(), NO_LOCK);
            if !joined {
                return Ok(1);
            }
            let l1 = &mut *legs.add(1);
            let open_leg =
                |slot: c_int, out_a: &mut i16, out_b: &mut i16| -> Result<_, SiftError> {
                    let mut rel = ptr::null_mut();
                    let bt = path_index(heap, index, spec.cast(), slot, &mut rel, out_a, out_b)?;
                    let oid = sift_cpg_rel_oid(rel.cast());
                    let pred = leg_predicate(bt)?;
                    Ok((rel, bt, oid, pred))
                };
            let (rel1, bt1, oid1, pred1) = open_leg(1, &mut l1.member, &mut l1.key)?;
            l1.btree = bt1;
            l1.rel = oid1;
            l1.pred = pred1;
            let (via, bt2, oid2, pred2) = open_leg(2, &mut l1.via_join, &mut l1.via_member)?;
            l1.via_btree = bt2;
            l1.via_rel = oid2;
            l1.via_pred = pred2;
            sift_cpg_table_close(rel1.cast(), NO_LOCK);
            sift_cpg_table_close(via.cast(), NO_LOCK);
            Ok(2)
        })();
        sift_cpg_table_close(heap, NO_LOCK);
        let n = work?;
        *out_n = n;
        Ok(())
    }
}
const _: usize = core::mem::size_of::<*const c_char>();
