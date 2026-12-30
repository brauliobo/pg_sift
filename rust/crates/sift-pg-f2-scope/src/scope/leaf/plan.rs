use crate::abi::consts::SIFT_BUDGET_WORK_MEM;
use crate::f2::scope::common::Datum;
use crate::f2::scope::exec::run::abi::{CSiftScopeDerivedDim, CSiftScopeDerivedInput};
use crate::host::{pg_mcxt_alloc, pg_mcxt_current, sift_host_pg_mcxt_delete};
use crate::scope::leaf::call_host_init;
use crate::shared::SIFT_MEM_GEN_BLOCK;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INT4OID;
use sift_abi::{HostMemCtx, HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn open_relation(oid: u32, f0: bool, f1: bool) -> Result<*mut u8, SiftError> {
    unsafe {
        match (f0, f1) {
            (true, true) => {
                call_host_init(leaf::primitives::TryOpenRelation::new(oid, 1), |r, e| {
                    r.call(e)
                })
                .map(|r| r.relation.cast())
            }
            (false, true) => call_host_init(leaf::primitives::TryOpenIndex::new(oid, 1), |r, e| {
                r.call(e)
            })
            .map(|r| r.index.cast()),
            (true, false) => {
                call_host_init(leaf::primitives::TableOpen::new(oid, 1), |r, e| r.call(e))
                    .map(|r| r.arg0.cast())
            }
            (false, false) => {
                call_host_init(leaf::primitives::IndexOpen::new(oid, 1), |r, e| r.call(e))
                    .map(|r| r.arg0.cast())
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn close_relation(f0: bool, f1: bool, rel: *mut HostRel) {
    unsafe {
        if !rel.is_null() {
            let lock = i32::from(f1);
            if f0 {
                leaf::primitives::RelationClose {
                    arg0: rel.cast(),
                    index0: lock,
                }
                .query();
            } else {
                leaf::primitives::IndexClose::new(lock, rel.cast()).query();
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn relation_identity(rel: *mut HostRel) -> (Datum, i64) {
    let mut a = leaf::primitives::RelationGetDescr::default();
    a.arg0 = rel.cast();
    unsafe { a.call(ptr::null_mut()) };
    (a.oid0 as usize, i64::from((a.index1 as u8) != b'i'))
}
pub(crate) unsafe fn relation_store_shape(
    f0: bool,
    rel: *mut HostRel,
    p0: *mut *mut u8,
    p1: *mut *mut u8,
    p2: *mut *mut u8,
) -> Result<(), SiftError> {
    let a = call_host_init(
        leaf::primitives::F2StoreOpen::new(rel.cast(), f0),
        |r, e| unsafe { r.call(e) },
    )?;
    let sc = unsafe { &*a.arg1.cast::<crate::shared::SiftColSchema>() };
    unsafe {
        *p0 = sc.cols.cast();
        *p1 = a.arg2.cast();
    }
    if !p2.is_null() {
        if f0 {
            unsafe { *p2 = ptr::null_mut() };
        } else {
            let rm = unsafe { leaf::primitives::RelationGetDescr::new(rel.cast()).query() };
            unsafe { *p2 = rm.arg3.cast() };
        }
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn encode_scope_key(oid: u32, km: *mut u8, d: Datum) -> Result<i64, SiftError> {
    call_host_init(
        leaf::custom_scan::ScopeKeyCode::new(oid, km.cast(), d as u64),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.number0)
}
#[inline]
pub(crate) unsafe fn decode_scope_key(oid: u32, km: *mut u8, k: i64) -> Result<Datum, SiftError> {
    call_host_init(
        leaf::custom_scan::ScopeKeyDatum::new(oid, km.cast(), k),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.value0 as usize)
}
#[inline]
pub(crate) unsafe fn plan_keymap(
    oid: u32,
    rel: *mut HostRel,
    ord: i32,
) -> Result<*mut u8, SiftError> {
    call_host_init(
        leaf::custom_scan::F2ScopePlanKeymap::new(oid, ord, rel.cast()),
        |r, e| unsafe { r.call(e) },
    )
    .map(|r| r.arg0.cast())
}
#[inline]
pub(crate) unsafe fn release_relation(rel: *mut HostRel) -> Result<(), SiftError> {
    let mut a = leaf::primitives::PgstatCountIndexScan::default();
    a.arg0 = rel.cast();
    call_host_init(a, |r, e| unsafe { r.call(e) }).map(drop)
}
pub(crate) unsafe fn repeatable_read_state(p0: *mut *mut u8) -> Result<i64, SiftError> {
    let env = unsafe { leaf::primitives::Catalog231::new(1).query() };
    if !env.flag1 {
        return Ok(0);
    }
    let mut a = leaf::custom_scan::EsSnapshot::default();
    a.arg0 = unsafe { (*p0).cast() };
    call_host_init(a, |r, e| unsafe { r.call(e) }).map(|r| i64::from(r.flag0))
}

#[repr(C)]
struct F2sVarFind {
    ninputs: c_int,
    max_dim: c_int,
    inputs: [CSiftScopeDerivedInput; 32],
    bad: bool,
}
pub(crate) unsafe fn f2s_pg_derived_init(
    css: *mut sift_abi::PgCustomScanState,
    de: *mut u8,
    dd: *mut CSiftScopeDerivedDim,
) -> Result<bool, SiftError> {
    let mut iv = F2sVarFind {
        ninputs: 0,
        max_dim: 0,
        inputs: [CSiftScopeDerivedInput::default(); 32],
        bad: false,
    };
    call_host_init(
        leaf::custom_scan::F2SFindVarWalk::new(de.cast(), (&raw mut iv).cast()),
        |r, e| unsafe { r.call(e) },
    )?;
    if iv.bad || iv.ninputs <= 0 {
        return Ok(false);
    }
    let td = call_host_init(
        leaf::custom_scan::CreateTemplateTupleDesc::new(iv.max_dim + 1),
        |r, e| unsafe { r.call(e) },
    )?;
    let desc = td.arg0;
    for a_idx in 0..=iv.max_dim {
        let _ = unsafe {
            leaf::custom_scan::TupleDescInitEntry::new(INT4OID, a_idx + 1, -1, desc).query()
        };
    }
    for i in 0..iv.ninputs as usize {
        let inp = iv.inputs[i];
        let att = inp.dim + 1;
        let _ = unsafe {
            leaf::custom_scan::TupleDescInitEntry::new(inp.in_type, att, inp.in_typmod, desc)
                .query()
        };
        if inp.in_collid != 0 {
            let _ = unsafe {
                leaf::custom_scan::TupleDescInitEntryCollation::new(inp.in_collid, att, desc)
                    .query()
            };
        }
    }
    let _ = unsafe { leaf::custom_scan::TupdescFinalize::new(desc).query() };
    let sl = call_host_init(
        leaf::custom_scan::MakeSingleTupleTableSlot::new(desc),
        |r, e| unsafe { r.call(e) },
    )?;
    let m = unsafe { leaf::custom_scan::Spec::new(css.cast()).query() };
    let ps = m.arg6;
    let estate = unsafe { *ps.cast::<*mut u8>().add(2) };
    let ec = call_host_init(
        leaf::custom_scan::CreateStandaloneExprContext {
            arg0: estate.cast(),
            ..Default::default()
        },
        |r, e| unsafe { r.call(e) },
    )?;
    let _ =
        unsafe { leaf::custom_scan::EcxtScantuple::new(ec.arg0.cast(), sl.arg0.cast()).query() };
    let ie = call_host_init(
        leaf::custom_scan::ExecInitExpr::new(de.cast(), ps),
        |r, e| unsafe { r.call(e) },
    )?;
    let in_bytes = (iv.ninputs as usize) * size_of::<CSiftScopeDerivedInput>();
    let in_buf = call_host_init(ptr::null_mut(), |out, err| {
        let p = unsafe { pg_mcxt_alloc(ptr::null_mut(), in_bytes, 0, false, err) };
        if p.is_null() {
            SiftStatus::ErrOom
        } else {
            *out = p;
            SiftStatus::Ok
        }
    })?;
    unsafe {
        sift_pg_base::guard::copy_opt(iv.inputs.as_ptr(), in_buf.cast(), iv.ninputs as usize);
        *dd = CSiftScopeDerivedDim {
            state: ie.arg0.cast(),
            slot: sl.arg0.cast(),
            ectx: ec.arg0.cast(),
            ninputs: iv.ninputs,
            inputs: in_buf.cast(),
        };
    }
    Ok(true)
}
use crate::f2::scope::store::impact_members::{CSiftF2MemberRead, CSiftF2MemberRow};
pub(crate) unsafe fn f2s_pg_live_key_members(
    base: *mut u8,
    owner: *mut u8,
    is_table: bool,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    km: *mut u8,
    key: i64,
) -> Result<Option<(*mut i64, i32)>, SiftError> {
    unsafe {
        let use_snap = if !snap.is_null() {
            snap
        } else {
            call_host_init(leaf::custom_scan::F2SFreshSnapshot::new(true), |r, e| {
                r.call(e)
            })?
            .arg0
            .cast()
        };
        let res = (|| -> Result<Option<(*mut i64, i32)>, SiftError> {
            let sspec = call_host_init(
                leaf::custom_scan::ScopeSpecs::new(ord, owner.cast()),
                |r, e| r.call(e),
            )?
            .arg0;
            if use_snap.is_null() || sspec.is_null() {
                return Ok(None);
            }
            let heap = if is_table {
                base
            } else {
                let rm = leaf::primitives::RelationGetDescr::new(base.cast()).query();
                call_host_init(leaf::primitives::TableOpen::new(rm.oid2, 1), |r, e| {
                    r.call(e)
                })?
                .arg0
                .cast()
            };
            if heap.is_null() {
                return Ok(None);
            }
            let body_res = (|| -> Result<Option<(*mut i64, i32)>, SiftError> {
                let old = pg_mcxt_current();
                let cx: *mut HostMemCtx = call_host_init(
                    leaf::primitives::MemAllocsetExactCreate::new(
                        old.cast(),
                        (c"sift scope cover members".as_ptr().cast_mut()).cast(),
                    ),
                    |r, e| r.call(e),
                )?
                .arg0
                .cast();
                let mut mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(cx));
                let mut sm = [0u64; 16];
                let mut r = CSiftF2MemberRead {
                    mem: crate::shared::CSiftMemTracker {
                        name: ptr::null(),
                        root_cx: ptr::null_mut(),
                        cls: 0,
                        budget: 0,
                        soft_limit: 0,
                        hard_limit: 0,
                        peak_bytes: 0,
                        checks: 0,
                        sample_mask: 0,
                        sample_cnt: 0,
                        last_used: 0,
                        admitted_bytes: 0,
                        admit_denied: false,
                        owns_cx: false,
                        parent: ptr::null_mut(),
                        base: 0,
                    },
                    out: sm.as_mut_ptr().cast(),
                    keys: &raw const key,
                    nkeys: 1,
                    _pad132: [0; 4],
                    rows: ptr::null_mut(),
                    last: Default::default(),
                    total: 0,
                    limit: 0,
                    map: ptr::null_mut(),
                    by_key: false,
                    _pad177: [0; 7],
                    key: 0,
                };
                let mb = leaf::primitives::MemBudgetBytes::new(SIFT_BUDGET_WORK_MEM, 1, 1).query();
                let share = ((mb.value0 as usize) / 4).max(SIFT_MEM_GEN_BLOCK);
                leaf::primitives::MemInitSub::new(
                    (&raw mut r.mem).cast(),
                    (c"agg_scope_dedup".as_ptr().cast_mut()).cast(),
                    cx.cast(),
                    share as u64,
                )
                .query();
                r.limit = (share / (size_of::<i64>() + size_of::<u32>()))
                    .min((i32::MAX - 1) as usize) as u32;
                let inner = (|| -> Result<Option<(*mut i64, i32)>, SiftError> {
                    let scx: *mut HostMemCtx = call_host_init(
                        leaf::primitives::MemAllocsetExactCreate::new(
                            cx.cast(),
                            (c"sift cover cursor".as_ptr().cast_mut()).cast(),
                        ),
                        |req, e| req.call(e),
                    )?
                    .arg0
                    .cast();
                    let sb = call_host_init(
                        leaf::custom_scan::SpoolBudget {
                            value0: (share / 16) as u64,
                            ..Default::default()
                        },
                        |req, e| req.call(e),
                    );
                    let sb = match sb {
                        Ok(v) => v,
                        Err(e) => {
                            sift_host_pg_mcxt_delete(scx, ptr::null_mut());
                            return Err(e);
                        }
                    };
                    r.rows = sb.arg0.cast();
                    let read_res = {
                        let _scx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scx);
                        call_host_init(
                            leaf::custom_scan::F2SReadMembers::new(
                                (&raw mut r).cast(),
                                heap.cast(),
                                owner.cast(),
                                sspec.cast(),
                                use_snap.cast(),
                                km.cast(),
                            ),
                            |req, e| req.call(e),
                        )
                    };
                    sift_host_pg_mcxt_delete(scx, ptr::null_mut());
                    read_res?;
                    if r.total > r.limit {
                        return Ok(None);
                    }
                    if r.last.weight > 0 {
                        let _ = leaf::custom_scan::SpoolBudget::new(
                            1,
                            r.rows.cast(),
                            (&raw mut r.last).cast(),
                            size_of::<CSiftF2MemberRow>() as u64,
                        )
                        .query();
                    }
                    mcxt.take();
                    let nout = r.total as i32;
                    let mut out_ptr = ptr::null_mut();
                    if r.total > 0 {
                        let buf = pg_mcxt_alloc(
                            ptr::null_mut(),
                            (r.total as usize) * size_of::<i64>(),
                            0,
                            false,
                            ptr::null_mut(),
                        )
                        .cast::<i64>();
                        if !buf.is_null() {
                            out_ptr = buf;
                            let _ = leaf::custom_scan::SpoolBudget {
                                index1: 2,
                                arg0: r.rows.cast(),
                                ..Default::default()
                            }
                            .query();
                            for i in 0..r.total as usize {
                                let mut row = CSiftF2MemberRow::default();
                                let _ = leaf::custom_scan::SpoolBudget::new(
                                    3,
                                    r.rows.cast(),
                                    (&raw mut row).cast(),
                                    size_of::<CSiftF2MemberRow>() as u64,
                                )
                                .query();
                                *buf.add(i) = row.id;
                            }
                        }
                    }
                    Ok(Some((out_ptr, nout)))
                })();
                if !r.rows.is_null() {
                    let _cl = leaf::custom_scan::SpoolBudget {
                        index1: 4,
                        arg0: r.rows.cast(),
                        ..Default::default()
                    }
                    .query();
                }
                let memory = (&raw mut r.mem).cast();
                leaf::primitives::MemUsed::new(memory).query();
                leaf::primitives::MemEnd::new(memory).query();
                mcxt.take();
                sift_host_pg_mcxt_delete(cx, ptr::null_mut());
                inner
            })();
            if !is_table {
                let _tc = leaf::primitives::TableClose::new(heap.cast()).query();
            }
            body_res
        })();
        if snap.is_null() && !use_snap.is_null() {
            let _ur = leaf::custom_scan::F2SFreshSnapshot {
                arg0: use_snap.cast(),
                ..Default::default()
            }
            .query();
        }
        res
    }
}
