use super::ext::{ApFunctionInfo, ApOperatorInfo, ApTypeCache, ApVariableStats};
use super::{ConstPtr, Ptr, try_pg};
use crate::pg::NodeOpt;
use core::cell::{RefCell, UnsafeCell};
use core::ffi::{CStr, c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{DATEOID, FLOAT4OID, INT2OID, INT4OID};
use sift_host::SiftError;
use sift_host::pg_consts::{ACCESS_SHARE_LOCK, pg_sqlstate};
use sift_pg_base::cstr::cstr_bytes_with_nul;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{externs, float4, mcxt, server};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;
use sift_plan_ir::pg_ext_types::{
    ApAggregate, ApClass, ApColumnStats, ApConstraint, ApEqualityOperator, ApHashOperators, ApIndex, ApJoinSupport,
    ApPageCosts, ApQualCost, ApRestrictionStats, ApSortOperators, ApTypeLayout, ApVariableRange,
};

const FIRST_GENBKI_OID: u32 = 10000;
const INTERNAL_OID: u32 = 2281;
const OP_NAME_CAP: usize = pg::NAMEDATALEN as usize;

#[derive(Clone, Copy, Default)]
struct TypeLayoutCache {
    oid: u32,
    byval: u64,
    align: u64,
    collation: u64,
    len: i64,
    width: i64,
}

impl TypeLayoutCache {
    fn into_layout(self) -> ApTypeLayout {
        ApTypeLayout {
            byval: self.byval,
            align: self.align,
            collation: self.collation,
            len: self.len,
            width: self.width,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct EqImgCache {
    oid: u32,
    val: u8,
}

#[derive(Clone, Copy)]
struct OpCache {
    oid: u32,
    name: [u8; OP_NAME_CAP],
    name_len: usize,
    function: u64,
    strict: u64,
    comm: u64,
    neg: u64,
    rest: u64,
    vol: u64,
}

impl Default for OpCache {
    fn default() -> Self {
        Self { oid: 0, name: [0; OP_NAME_CAP], name_len: 0, function: 0, strict: 0, comm: 0, neg: 0, rest: 0, vol: 0 }
    }
}

#[derive(Clone, Copy, Default)]
struct BtreeOpCache {
    oid: u32,
    opclass: u32,
    opfamily: u32,
}

sift_pg_base::pg_backend_local! {
    static TYPE_LAYOUT_CACHE: RefCell<[TypeLayoutCache; 256]> = RefCell::new([TypeLayoutCache::default(); 256]);
    static EQ_IMG_CACHE: RefCell<[EqImgCache; 256]> = RefCell::new([EqImgCache::default(); 256]);
    static BTREE_OP_CACHE: RefCell<[BtreeOpCache; 256]> = RefCell::new([BtreeOpCache::default(); 256]);
    static OP_CACHE: RefCell<[OpCache; 256]> = RefCell::new([OpCache::default(); 256]);
    static MCV_SLOT: UnsafeCell<MaybeUninit<pg::AttStatsSlot>> = const { UnsafeCell::new(MaybeUninit::uninit()) };
}

unsafe extern "C" {
    static mut sift_stat_v: i64;
}

#[inline]
pub(super) fn arr_nitems(arr: &pg::ArrayType) -> c_int {
    // SAFETY: `ArrayType` is immediately followed by `ndim` `c_int` dimension lengths.
    unsafe {
        pg::ArrayGetNItems(
            arr.ndim,
            ptr::from_ref(arr).cast::<u8>().add(size_of::<pg::ArrayType>()).cast::<c_int>().cast_mut(),
        )
    }
}

#[inline]
fn arr_single_elem(arr: &pg::ArrayType, is_oid: bool) -> Option<u32> {
    // SAFETY: `arr` is a detoasted `ArrayType`; check 1D non-null single-element before reading element 0.
    unsafe {
        let dims = ptr::from_ref(arr).cast::<u8>().add(size_of::<pg::ArrayType>()).cast::<c_int>();
        if arr.ndim != 1 || arr.dataoffset != 0 || *dims != 1 {
            return None;
        }
        let off = (size_of::<pg::ArrayType>() + 2 * size_of::<c_int>() + 7) & !7;
        let data = ptr::from_ref(arr).cast::<u8>().add(off);
        Some(if is_oid {
            ptr::read_unaligned(data.cast::<u32>())
        } else {
            u32::from(ptr::read_unaligned(data.cast::<i16>()) as u16)
        })
    }
}

#[inline]
fn release_var_stats(vd: &pg::VariableStatData) {
    if !vd.statsTuple.is_null()
        && let Some(free_fn) = vd.freefunc
    {
        // SAFETY: `vd` was populated by `examine_variable` / `get_restriction_variable`.
        unsafe { free_fn(vd.statsTuple) };
    }
}

#[inline]
fn fetch_type_layout(oid: u32) -> Result<TypeLayoutCache, SiftError> {
    try_pg(|| {
        // SAFETY: Called on a PG backend thread with valid type OID.
        unsafe {
            let (mut len, mut byval, mut align) = (0i16, false, 0 as c_char);
            pg::get_typlenbyvalalign(oid, &raw mut len, &raw mut byval, &raw mut align);
            TypeLayoutCache {
                oid,
                byval: u64::from(byval),
                align: u64::from(align as u8),
                collation: u64::from(pg::get_typcollation(oid)),
                len: i64::from(len),
                width: i64::from(pg::get_typavgwidth(oid, -1)),
            }
        }
    })
}

pub(crate) fn type_layout(oid: u32) -> Result<ApTypeLayout, SiftError> {
    if oid != 0 && oid < pg::FirstNormalObjectId {
        let slot = (oid & 255) as usize;
        if let Some(hit) = TYPE_LAYOUT_CACHE.with(|c| {
            let entry = c.borrow()[slot];
            (entry.oid == oid).then_some(entry.into_layout())
        }) {
            return Ok(hit);
        }
        let val = fetch_type_layout(oid)?;
        TYPE_LAYOUT_CACHE.with(|c| c.borrow_mut()[slot] = val);
        return Ok(val.into_layout());
    }
    Ok(fetch_type_layout(oid)?.into_layout())
}

pg_direct!(pub(crate) type_array(oid: u32) -> u64 => u64::from(pg::get_array_type(oid)));
pg_direct!(pub(crate) type_row(oid: u32) -> u64 => u64::from(pg::type_is_rowtype(oid)));
pg_direct!(pub(crate) type_is_array(oid: u32) -> u64 => u64::from(pg::get_element_type(oid) != 0));
pg_direct!(pub(crate) type_collatable(oid: u32) -> u64 => u64::from(pg::type_is_collatable(oid)));

pub(crate) fn type_byval(oid: u32) -> Result<u64, SiftError> {
    if oid != 0 && oid < pg::FirstNormalObjectId {
        let slot = (oid & 255) as usize;
        if let Some(hit) = TYPE_LAYOUT_CACHE.with(|c| {
            let entry = c.borrow()[slot];
            (entry.oid == oid).then_some(entry.byval)
        }) {
            return Ok(hit);
        }
    }
    try_pg(|| {
        // SAFETY: Called on a PG backend thread.
        u64::from(unsafe { pg::get_typbyval(oid) })
    })
}

fn fetch_equal_image(oid: u32) -> Result<bool, SiftError> {
    try_pg(|| {
        // SAFETY: Called on a PG backend thread.
        unsafe {
            let opc = pg::GetDefaultOpClass(oid, pg::BTREE_AM_OID);
            let proc = if opc != 0 {
                pg::get_opfamily_proc(pg::get_opclass_family(opc), oid, oid, pg::BTEQUALIMAGE_PROC as i16)
            } else {
                0
            };
            proc != 0 && pg::OidFunctionCall1Coll(proc, 0, pg::get_opclass_input_type(opc) as usize) != 0
        }
    })
}

pub(crate) fn equal_image(oid: u32) -> Result<u64, SiftError> {
    if oid != 0 && oid < pg::FirstNormalObjectId {
        let slot = (oid & 255) as usize;
        if let Some(hit) = EQ_IMG_CACHE.with(|c| {
            let entry = c.borrow()[slot];
            (entry.oid == oid && entry.val != 0).then_some(u64::from(entry.val - 1))
        }) {
            return Ok(hit);
        }
        let ok = fetch_equal_image(oid)?;
        EQ_IMG_CACHE.with(|c| c.borrow_mut()[slot] = EqImgCache { oid, val: if ok { 2 } else { 1 } });
        return Ok(u64::from(ok));
    }
    Ok(u64::from(fetch_equal_image(oid)?))
}

pg_direct!(binary_coercible_slow(source: u32, target: u32) -> u64 => u64::from(pg::IsBinaryCoercible(source, target)));
pg_direct!(opclass_family_raw(opc: u32) -> u32 => pg::get_opclass_family(opc));

pub(crate) fn binary_coercible(source: u32, target: u32) -> Result<u64, SiftError> {
    if source == target { Ok(1) } else { binary_coercible_slow(source, target) }
}
fn fetch_btree_op(oid: u32) -> Result<(u32, u32), SiftError> {
    let opc = crate::hooks::default_btree_opclass(oid)?;
    let opf = if opc != 0 { opclass_family_raw(opc)? } else { 0 };
    Ok((opc, opf))
}

fn btree_op_cached(oid: u32) -> Result<(u32, u32), SiftError> {
    if oid != 0 && oid < pg::FirstNormalObjectId {
        let slot = (oid & 255) as usize;
        if let Some(hit) = BTREE_OP_CACHE.with(|c| {
            let entry = c.borrow()[slot];
            (entry.oid == oid).then_some((entry.opclass, entry.opfamily))
        }) {
            return Ok(hit);
        }
        let (opclass, opfamily) = fetch_btree_op(oid)?;
        BTREE_OP_CACHE.with(|c| c.borrow_mut()[slot] = BtreeOpCache { oid, opclass, opfamily });
        return Ok((opclass, opfamily));
    }
    fetch_btree_op(oid)
}

pub(crate) fn btree_class(oid: u32) -> Result<u64, SiftError> {
    Ok(u64::from(btree_op_cached(oid)?.0))
}

pub(crate) fn btree_family(oid: u32) -> Result<u64, SiftError> {
    Ok(u64::from(btree_op_cached(oid)?.1))
}

pg_direct!(pub(crate) sort_operators(ty: u64, ordering: u64, equality: u64) -> ApSortOperators => {
    let (mut sort, mut eq, mut hashable) = (0u32, 0u32, false);
    pg::get_sort_group_operators(
        ty as u32,
        ordering != 0,
        equality != 0,
        false,
        &raw mut sort,
        &raw mut eq,
        ptr::null_mut(),
        &raw mut hashable,
    );
    ApSortOperators { sort: u64::from(sort), eq: u64::from(eq), hashable: u64::from(hashable) }
});

pg_direct!(pub(crate) equality_operator(ordering: u64) -> ApEqualityOperator => {
    let mut reverse = false;
    let eq = pg::get_equality_op_for_ordering_op(ordering as u32, &raw mut reverse);
    ApEqualityOperator { eq: u64::from(eq), reverse: u64::from(reverse) }
});

pg_direct!(pub(crate) join_support(op: u64, ty: u64) -> ApJoinSupport => {
    let (mut lhs, mut rhs) = (0u32, 0u32);
    let ok = pg::get_op_hash_functions(op as u32, &raw mut lhs, &raw mut rhs);
    let flags = u64::from(pg::op_hashjoinable(op as u32, ty as u32))
        | (u64::from(pg::op_mergejoinable(op as u32, ty as u32)) << 1)
        | (u64::from(ok) << 2);
    ApJoinSupport { flags, lhs: u64::from(lhs), rhs: u64::from(rhs) }
});

pg_direct!(pub(crate) hash_operators(op: u64) -> ApHashOperators => {
    let (mut lhs, mut rhs) = (0u32, 0u32);
    let ok = pg::get_compatible_hash_operators(op as u32, &raw mut lhs, &raw mut rhs);
    ApHashOperators { compatible: u64::from(ok), lhs: u64::from(lhs), rhs: u64::from(rhs) }
});

#[inline]
fn missing_function(oid: u32) -> SiftError {
    SiftError::host_sqlstate(pg_sqlstate(b"42883"), format!("cache lookup failed for function {oid}"))
}

pub(crate) fn operator_info(oid: u64) -> Result<ApOperatorInfo, SiftError> {
    let op = oid as u32;
    if op == 0 {
        return Ok(ApOperatorInfo::default());
    }
    if op < pg::FirstNormalObjectId {
        let slot = (op & 255) as usize;
        let cached = OP_CACHE.with(|c| {
            let e = c.borrow()[slot];
            (e.oid == op).then_some(e)
        });
        if let Some(e) = cached {
            let nm = mcxt::pg_alloc_cur(e.name_len, false)?;
            // SAFETY: `nm` has `e.name_len` writable bytes and `e.name` holds the NUL-terminated operator name.
            unsafe { sift_pg_base::guard::copy_opt(e.name.as_ptr(), nm, e.name_len) };
            return Ok(ApOperatorInfo {
                name: nm.cast(),
                function: e.function,
                strict: e.strict,
                commutator: e.comm,
                negator: e.neg,
                restriction: e.rest,
                volatility: e.vol,
            });
        }
    }
    let (info, cache_entry) = try_pg(|| -> Result<(ApOperatorInfo, Option<OpCache>), SiftError> {
        // SAFETY: Called on a PG backend thread with valid operator OID.
        unsafe {
            let t = pg::SearchSysCache1(pg::SysCacheIdentifier::OPEROID, op as usize);
            if t.is_null() {
                return Err(SiftError::host_sqlstate(
                    pg_sqlstate(b"42883"),
                    format!("cache lookup failed for operator {op}"),
                ));
            }
            let o = &*pg::GETSTRUCT::<pg::FormData_pg_operator>(t);
            let proc = pg::SearchSysCache1(pg::SysCacheIdentifier::PROCOID, o.oprcode as usize);
            if proc.is_null() {
                let code = o.oprcode;
                pg::ReleaseSysCache(t);
                return Err(missing_function(code));
            }
            let f = &*pg::GETSTRUCT::<pg::FormData_pg_proc>(proc);
            let raw_name = o.oprname.data.as_ptr();
            let info = ApOperatorInfo {
                name: pg::pstrdup(raw_name).cast(),
                function: u64::from(o.oprcode),
                strict: u64::from(f.proisstrict),
                commutator: u64::from(o.oprcom),
                negator: u64::from(o.oprnegate),
                restriction: u64::from(o.oprrest),
                volatility: u64::from(f.provolatile as u8),
            };
            let cache_entry = (op < pg::FirstNormalObjectId).then(|| {
                let bytes = cstr_bytes_with_nul(raw_name);
                let mut name = [0u8; OP_NAME_CAP];
                let copy_len = bytes.len().min(OP_NAME_CAP);
                name[..copy_len].copy_from_slice(&bytes[..copy_len]);
                name[OP_NAME_CAP - 1] = 0;
                OpCache {
                    oid: op,
                    name,
                    name_len: copy_len,
                    function: info.function,
                    strict: info.strict,
                    comm: info.commutator,
                    neg: info.negator,
                    rest: info.restriction,
                    vol: info.volatility,
                }
            });
            pg::ReleaseSysCache(proc);
            pg::ReleaseSysCache(t);
            Ok((info, cache_entry))
        }
    })??;
    if let Some(entry) = cache_entry {
        OP_CACHE.with(|c| c.borrow_mut()[(op & 255) as usize] = entry);
    }
    Ok(info)
}

pub(crate) fn function_info(oid: u64) -> Result<ApFunctionInfo, SiftError> {
    if oid == 0 {
        return Ok(ApFunctionInfo::default());
    }
    try_pg(|| -> Result<ApFunctionInfo, SiftError> {
        // SAFETY: Called on a PG backend thread with valid function OID.
        unsafe {
            let proc = pg::SearchSysCache1(pg::SysCacheIdentifier::PROCOID, oid as usize);
            if proc.is_null() {
                return Err(missing_function(oid as u32));
            }
            let f = &*pg::GETSTRUCT::<pg::FormData_pg_proc>(proc);
            let info = ApFunctionInfo {
                name: pg::pstrdup(f.proname.data.as_ptr()).cast(),
                namespace: u64::from(f.pronamespace),
                result_type: u64::from(f.prorettype),
                strict: u64::from(f.proisstrict),
                volatility: u64::from(f.provolatile as u8),
                parallel: u64::from(f.proparallel as u8),
            };
            pg::ReleaseSysCache(proc);
            Ok(info)
        }
    })?
}

pg_direct!(pub(crate) lookup_function(ty: u64, name: Ptr) -> u64 => {
    let t = ty as u32;
    let l = server::lappend(
        server::lappend(ptr::null_mut(), pg::makeString(c"pg_catalog".as_ptr().cast_mut()).cast()),
        pg::makeString(name.cast()).cast(),
    );
    u64::from(pg::LookupFuncName(l.cast(), 1, &raw const t, false))
});

pg_direct!(pub(crate) lookup_operator(lhs: u64, rhs: u64, catalog: u64, name: Ptr) -> u64 => {
    let l = if catalog != 0 {
        server::lappend(
            server::lappend(ptr::null_mut(), pg::makeString(c"pg_catalog".as_ptr().cast_mut()).cast()),
            pg::makeString(name.cast()).cast(),
        )
    } else {
        server::lappend(ptr::null_mut(), pg::makeString(name.cast()).cast())
    };
    u64::from(pg::OpernameGetOprid(l.cast(), lhs as u32, rhs as u32))
});

pg_direct!(pub(crate) compatible_equality(left: u64, right: u64) -> u64 => u64::from(pg::equality_ops_are_compatible(left as u32, right as u32)));
pg_direct!(pub(crate) family_member(family: u64, lhs: u64, rhs: u64, number: i64) -> u64 => u64::from(pg::get_opfamily_member(family as u32, lhs as u32, rhs as u32, number as i16)));

pg_direct!(pub(crate) type_cache(oid: u64, flags: i64) -> ApTypeCache => {
    let tc = pg::lookup_type_cache(oid as u32, flags as c_int);
    let r = &*tc;
    ApTypeCache {
        cache: tc.cast(),
        element: r.rngelemtype.cast(),
        eq: u64::from(r.eq_opr),
        lt: u64::from(r.lt_opr),
        gt: u64::from(r.gt_opr),
        btree_family: u64::from(r.btree_opf),
        hash_proc: u64::from(r.hash_proc),
        collation: u64::from(r.rng_collation),
        element_type: if r.rngelemtype.is_null() { 0 } else { u64::from((*r.rngelemtype).type_id) },
        input_type: u64::from(r.btree_opintype),
    }
});

pg_direct!(pub(crate) constraint_info(foreign_key: i64, oid: u64, attno: i64, ref_oid: u64, ref_attno: i64, op: u64, family: u64, collation: u64) -> ApConstraint => {
    let (is_fk, relid, att, confrel, confatt, eqop) = (foreign_key != 0, oid as u32, attno as i16, ref_oid as u32, ref_attno as i16, op as u32);
    let (mut opf, mut coll) = (family as u32, collation as u32);
    let cr = pg::table_open(pg::ConstraintRelationId, ACCESS_SHARE_LOCK);
    let mut ky = pg::ScanKeyData::new_zeroed();
    pg::ScanKeyInit(
        &raw mut ky,
        pg::Anum_pg_constraint_conrelid as i16,
        pg::BTEqualStrategyNumber as u16,
        pg::F_OIDEQ,
        relid as usize,
    );
    let sc = pg::systable_beginscan(cr, pg::ConstraintRelidTypidNameIndexId, true, ptr::null_mut(), 1, &raw mut ky);
    let single = |tup: pg::HeapTuple, col: c_int, is_oid: bool| -> Option<u32> {
        let mut isnull = false;
        let d = pg::heap_getattr(tup, col, (*cr).rd_att, &mut isnull);
        if isnull {
            return None;
        }
        let arr = &*pg::pg_detoast_datum(d as *mut pg::varlena).cast::<pg::ArrayType>();
        arr_single_elem(arr, is_oid)
    };
    let mut found = false;
    loop {
        let tup = pg::systable_getnext(sc);
        if tup.is_null() {
            break;
        }
        let con = &*pg::GETSTRUCT::<pg::FormData_pg_constraint>(tup);
        let Some(a1) = single(tup, pg::Anum_pg_constraint_conkey, false) else {
            continue;
        };
        if !con.convalidated || con.condeferrable || (a1 as i16) != att {
            continue;
        }
        if !is_fk {
            let ct = con.contype as u8;
            if (ct != b'p' && ct != b'u') || con.conindid == 0 {
                continue;
            }
            let ixt = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, con.conindid as usize);
            if ixt.is_null() {
                continue;
            }
            let ix = &*pg::GETSTRUCT::<pg::FormData_pg_index>(ixt);
            let indkey0 = *ix.indkey.values.as_ptr();
            if ix.indisunique
                && ix.indimmediate
                && ix.indisvalid
                && ix.indislive
                && (!ix.indcheckxmin
                    || sift_abi::xid::xid_precedes(
                        pg::HeapTupleHeaderGetXmin((*ixt).t_data),
                        pg::TransactionXmin,
                    ))
                && ix.indnkeyatts == 1
                && indkey0 == att
                && pg::heap_attisnull(ixt, pg::Anum_pg_index_indpred as c_int, ptr::null_mut())
                && pg::heap_attisnull(ixt, pg::Anum_pg_index_indexprs as c_int, ptr::null_mut())
            {
                let indclass = pg::SysCacheGetAttrNotNull(
                    pg::SysCacheIdentifier::INDEXRELID,
                    ixt,
                    pg::Anum_pg_index_indclass as i16,
                ) as *const pg::oidvector;
                let indcoll = pg::SysCacheGetAttrNotNull(
                    pg::SysCacheIdentifier::INDEXRELID,
                    ixt,
                    pg::Anum_pg_index_indcollation as i16,
                ) as *const pg::oidvector;
                opf = pg::get_opclass_family(*(*indclass).values.as_ptr());
                coll = *(*indcoll).values.as_ptr();
                found = opf != 0;
            }
            pg::ReleaseSysCache(ixt);
        } else if con.contype as u8 == b'f'
            && con.confrelid == confrel
            && single(tup, pg::Anum_pg_constraint_confkey, false).is_some_and(|a2| (a2 as i16) == confatt)
            && single(tup, pg::Anum_pg_constraint_conpfeqop, true)
                .is_some_and(|pfeq| eqop == pfeq || pg::equality_ops_are_compatible(eqop, pfeq))
        {
            found = true;
        }
        if found {
            break;
        }
    }
    pg::systable_endscan(sc);
    pg::table_close(cr, ACCESS_SHARE_LOCK);
    ApConstraint { ok: u64::from(found), family: u64::from(opf), collation: u64::from(coll) }
});

pg_direct!(pub(crate) attribute_statistics(entry: NodeOpt<'_>, data: NodeOpt<'_>, attno: i64) -> () => {
    let rte = &*entry.as_ptr().cast::<pg::RangeTblEntry>();
    let vd = &mut *data.as_ptr().cast::<pg::VariableStatData>();
    vd.statsTuple = pg::SearchSysCache3(
        pg::SysCacheIdentifier::STATRELATTINH,
        rte.relid as usize,
        pg::Int16GetDatum(attno as i16),
        usize::from(rte.inh),
    );
    vd.freefunc = (!vd.statsTuple.is_null()).then_some(pg::ReleaseSysCache);
    vd.acl_ok = !vd.statsTuple.is_null()
        && rte.securityQuals.is_null()
        && (pg::pg_class_aclcheck(rte.relid, pg::GetUserId(), pg::ACL_SELECT as u64) == pg::AclResult::ACLCHECK_OK
            || pg::pg_attribute_aclcheck(rte.relid, attno as i16, pg::GetUserId(), pg::ACL_SELECT as u64)
                == pg::AclResult::ACLCHECK_OK);
});

pg_direct!(pub(crate) has_subclass(oid: u64) -> u64 => u64::from(pg::has_subclass(oid as u32)));
pg_direct!(pub(crate) attribute_name(oid: u64, attno: i64, missing_ok: u64) -> Ptr => pg::get_attname(oid as u32, attno as i16, missing_ok != 0).cast());
pg_direct!(pub(crate) inheritors(oid: u64, lock: i64) -> Ptr => pg::find_all_inheritors(oid as u32, lock as c_int, ptr::null_mut()).cast());
pg_direct!(pub(crate) relation_indexes(rel: Ptr) -> Ptr => pg::RelationGetIndexList(rel.cast()).cast());
pg_direct!(pub(crate) index_predicate(rel: Ptr) -> Ptr => pg::RelationGetIndexPredicate(rel.cast()).cast());
pg_direct!(pub(crate) column_default(rel: Ptr, attno: i64) -> Ptr => pg::expression_planner(pg::build_column_default(rel.cast(), attno as c_int).cast()).cast());

pg_direct!(pub(crate) lookup_aggregate(oid: u64, root: Ptr) -> ApAggregate => {
    let tp = pg::SearchSysCache1(pg::SysCacheIdentifier::AGGFNOID, oid as usize);
    if tp.is_null() {
        return ApAggregate::default();
    }
    let ag = &*pg::GETSTRUCT::<pg::FormData_pg_aggregate>(tp);
    let mut qc = pg::QualCost { startup: 0.0, per_tuple: 0.0 };
    if !root.is_null() {
        pg::add_function_cost(root.cast(), ag.aggtransfn, ptr::null_mut(), &raw mut qc);
    }
    let out = ApAggregate {
        found: 1,
        transition: u64::from(ag.aggtranstype),
        internal: u64::from(ag.aggtranstype == INTERNAL_OID && ag.aggtransspace <= 0),
        cost: qc.per_tuple,
    };
    pg::ReleaseSysCache(tp);
    out
});

pg_direct!(pub(crate) lookup_class(oid: u64) -> ApClass => {
    let tp = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, oid as usize);
    if tp.is_null() {
        return ApClass::default();
    }
    let c = &*pg::GETSTRUCT::<pg::FormData_pg_class>(tp);
    let out = ApClass {
        found: 1,
        am: u64::from(c.relam),
        tablespace: u64::from(c.reltablespace),
        pages: f64::from(c.relpages),
        tuples: f64::from(c.reltuples),
    };
    pg::ReleaseSysCache(tp);
    out
});

pg_direct!(pub(crate) lookup_index(oid: u64, att: i64) -> ApIndex => {
    let tp = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, oid as usize);
    if tp.is_null() {
        return ApIndex::default();
    }
    let ix = &*pg::GETSTRUCT::<pg::FormData_pg_index>(tp);
    let flags = u64::from(ix.indisunique)
        | (u64::from(ix.indimmediate) << 1)
        | (u64::from(ix.indisvalid) << 2)
        | (u64::from(ix.indislive) << 3)
        | (u64::from(pg::heap_attisnull(tp, pg::Anum_pg_index_indpred as c_int, ptr::null_mut())) << 4)
        | (u64::from(pg::heap_attisnull(tp, pg::Anum_pg_index_indexprs as c_int, ptr::null_mut())) << 5);
    let indkeys = sift_pg_base::guard::opt_slice(ix.indkey.values.as_ptr(), ix.indnatts.max(0) as usize);
    let first = indkeys.first().map_or(0, |&v| i64::from(v));
    let key = if att >= 1 { indkeys.get((att - 1) as usize).map_or(0, |&v| i64::from(v)) } else { 0 };
    let out = ApIndex {
        found: 1,
        flags,
        relation: u64::from(ix.indrelid),
        keys: i64::from(ix.indnkeyatts),
        attributes: i64::from(ix.indnatts),
        first,
        key,
    };
    pg::ReleaseSysCache(tp);
    out
});

pg_direct!(pub(crate) lookup_not_null(oid: u64, att: i64) -> u64 => {
    let tp = pg::SearchSysCache2(pg::SysCacheIdentifier::ATTNUM, oid as usize, pg::Int16GetDatum(att as i16));
    let ok = !tp.is_null()
        && (*pg::GETSTRUCT::<pg::FormData_pg_attribute>(tp)).attnotnull
        && sift_pg_sys::version::att_notnull_validated(oid as u32, att as i16);
    if !tp.is_null() {
        pg::ReleaseSysCache(tp);
    }
    u64::from(ok)
});

pg_direct!(pub(crate) lookup_column_stats(oid: u64, att: i64, ty: u64) -> ApColumnStats => {
    let tp = pg::SearchSysCache3(
        pg::SysCacheIdentifier::STATRELATTINH,
        oid as usize,
        pg::Int16GetDatum(att as i16),
        0,
    );
    if tp.is_null() {
        return ApColumnStats::default();
    }
    let st = &*pg::GETSTRUCT::<pg::FormData_pg_statistic>(tp);
    let mut has_nan = false;
    if ty != 0 {
        for kind in [pg::STATISTIC_KIND_MCV as c_int, pg::STATISTIC_KIND_HISTOGRAM as c_int] {
            let mut sl = pg::AttStatsSlot::new_zeroed();
            if !pg::get_attstatsslot(&raw mut sl, tp, kind, 0, pg::ATTSTATSSLOT_VALUES as c_int) {
                continue;
            }
            for &v in sift_pg_base::guard::opt_slice(sl.values, sl.nvalues.max(0) as usize) {
                let f = if ty as u32 == FLOAT4OID { float4::wide(f32::from_bits(v as u32)) } else { f64::from_bits(v as u64) };
                if f.is_nan() {
                    has_nan = true;
                    break;
                }
            }
            pg::free_attstatsslot(&raw mut sl);
            if has_nan {
                break;
            }
        }
    }
    let out = ApColumnStats {
        found: 1,
        nan: u64::from(has_nan),
        distinct_count: f64::from(st.stadistinct),
        width: f64::from(st.stawidth),
    };
    pg::ReleaseSysCache(tp);
    out
});

pg_direct!(pub(crate) index_am(name: Ptr, len: u64) -> u64 => u64::from(pg::get_index_am_oid(pg::pnstrdup(name.cast(), len as usize), true)));
pg_direct!(pub(crate) qualified_name(oid: u64) -> Ptr => pg::quote_qualified_identifier(pg::get_namespace_name(pg::get_rel_namespace(oid as u32)), pg::get_rel_name(oid as u32)).cast());
pg_direct!(pub(crate) literal(value: ConstPtr, len: u64) -> Ptr => pg::quote_literal_cstr(pg::pnstrdup(value.cast(), len as usize)).cast());
pg_direct!(pub(crate) namespace(name: Ptr) -> u64 => u64::from(pg::get_namespace_oid(name.cast(), true)));
pg_direct!(pub(crate) average_width(oid: u64, att: u64) -> i64 => i64::from(pg::get_attavgwidth(oid as u32, att as i16)));
pg_direct!(pub(crate) clause_selectivity(root: Ptr, clauses: Ptr, rel: i64, join_type: i64, join_info: Ptr) -> f64 => pg::clause_selectivity(root.cast(), clauses.cast(), rel as c_int, pg::JoinType(join_type as u32), join_info.cast()));

pg_direct!(pub(crate) qual_cost(qual: Ptr, root: Ptr, is_list: i64) -> ApQualCost => {
    let mut qc = pg::QualCost { startup: 0.0, per_tuple: 0.0 };
    if is_list != 0 {
        pg::cost_qual_eval(&raw mut qc, qual.cast(), root.cast());
    } else {
        pg::cost_qual_eval_node(&raw mut qc, qual.cast(), root.cast());
    }
    ApQualCost { startup: qc.startup, per_tuple: qc.per_tuple }
});

pg_direct!(pub(crate) page_costs(oid: u64) -> ApPageCosts => {
    let (mut random, mut sequential) = (0.0, 0.0);
    pg::get_tablespace_page_costs(oid as u32, &raw mut random, &raw mut sequential);
    ApPageCosts { random, sequential }
});

pg_direct!(pub(crate) free_stats_slot(slot: Ptr) -> () => {
    if !slot.is_null() {
        pg::free_attstatsslot(slot.cast());
    }
});

pg_direct!(pub(crate) variable_stats(root: Ptr, node: Ptr, kind: i64, initial: f64) -> ApVariableStats => {
    let mut out = ApVariableStats { value: initial, ..ApVariableStats::default() };
    let mut vd = pg::VariableStatData::new_zeroed();
    let mut isdef = true;
    pg::examine_variable(root.cast(), node.cast(), 0, &raw mut vd);
    let nd = pg::get_variable_numdistinct(&raw mut vd, &raw mut isdef);
    if kind == 1 && !vd.statsTuple.is_null() {
        let mut sl = pg::AttStatsSlot::new_zeroed();
        if pg::get_attstatsslot(&raw mut sl, vd.statsTuple, pg::STATISTIC_KIND_DECHIST as c_int, 0, pg::ATTSTATSSLOT_NUMBERS as c_int) {
            out.value = sift_pg_base::guard::opt_slice(sl.numbers, sl.nnumbers.max(0) as usize)
                .last()
                .map_or(initial, |&v| f64::from(v));
            pg::free_attstatsslot(&raw mut sl);
        }
    } else if kind == 2 && !vd.statsTuple.is_null() {
        let mut sl = pg::AttStatsSlot::new_zeroed();
        if pg::get_attstatsslot(&raw mut sl, vd.statsTuple, pg::STATISTIC_KIND_CORRELATION as c_int, 0, pg::ATTSTATSSLOT_NUMBERS as c_int) {
            out.value = if sl.nnumbers > 0 { f64::from(*sl.numbers).abs() } else { 0.0 };
            pg::free_attstatsslot(&raw mut sl);
        }
    } else if kind == 3 && !vd.statsTuple.is_null() {
        let slot_ptr = MCV_SLOT.with(|cell| (*cell.get()).as_mut_ptr());
        let got = pg::get_attstatsslot(slot_ptr, vd.statsTuple, pg::STATISTIC_KIND_MCV as c_int, 0, pg::ATTSTATSSLOT_NUMBERS as c_int);
        out.numbers = if got { (*slot_ptr).numbers.cast() } else { ptr::null_mut() };
        out.slot = if got { slot_ptr.cast() } else { ptr::null_mut() };
        out.count = if got { i64::from((*slot_ptr).nnumbers) } else { 0 };
        out.value = f64::from((*pg::GETSTRUCT::<pg::FormData_pg_statistic>(vd.statsTuple)).stanullfrac);
    }
    out.found = u64::from(!vd.statsTuple.is_null());
    out.default_estimate = u64::from(isdef);
    out.unique = u64::from(vd.isunique);
    out.distinct_count = nd;
    release_var_stats(&vd);
    out
});

pg_direct!(pub(crate) restriction_stats(root: Ptr, node: Ptr, rel: i64) -> ApRestrictionStats => {
    let mut vd = pg::VariableStatData::new_zeroed();
    let (mut ot, mut ol) = (ptr::null_mut(), false);
    let got = pg::get_restriction_variable(root.cast(), node.cast(), rel as c_int, &raw mut vd, &raw mut ot, &raw mut ol);
    let has_stats = got && !vd.statsTuple.is_null();
    if got {
        release_var_stats(&vd);
    }
    ApRestrictionStats { found: u64::from(got), has_stats: u64::from(has_stats) }
});

pg_direct!(pub(crate) mcv_hit(root: NodeOpt<'_>, node: NodeOpt<'_>, rel: i64) -> u64 => {
    let oe = &*node.as_ptr().cast::<pg::OpExpr>();
    let mut vd = pg::VariableStatData::new_zeroed();
    let (mut ot, mut ol, mut hit) = (ptr::null_mut(), false, false);
    let got = pg::get_restriction_variable(root.as_ptr().cast(), oe.args, rel as c_int, &raw mut vd, &raw mut ot, &raw mut ol);
    if got && !vd.statsTuple.is_null() && !ot.is_null() && (*ot).type_ == pg::NodeTag::T_Const {
        let c = &*ot.cast::<pg::Const>();
        if !c.constisnull {
            let mut sl = pg::AttStatsSlot::new_zeroed();
            if pg::get_attstatsslot(&raw mut sl, vd.statsTuple, pg::STATISTIC_KIND_MCV as c_int, 0, pg::ATTSTATSSLOT_VALUES as c_int) {
                let mut fi = pg::FmgrInfo::new_zeroed();
                pg::fmgr_info(pg::get_opcode(oe.opno), &raw mut fi);
                for &v in sift_pg_base::guard::opt_slice(sl.values, sl.nvalues.max(0) as usize) {
                    let (a, b) = if ol { (v, c.constvalue) } else { (c.constvalue, v) };
                    if pg::FunctionCall2Coll(&raw mut fi, oe.inputcollid, a, b) != 0 {
                        hit = true;
                        break;
                    }
                }
                pg::free_attstatsslot(&raw mut sl);
            }
        }
    }
    if got {
        release_var_stats(&vd);
    }
    u64::from(hit)
});

pg_direct!(pub(crate) variable_range(root: NodeOpt<'_>, node: NodeOpt<'_>, unique_only: u64) -> ApVariableRange => {
    let v = &*node.as_ptr().cast::<pg::Var>();
    let mut vd = pg::VariableStatData::new_zeroed();
    let mut isdef = true;
    let (mut lo, mut hi) = (i64::MAX, i64::MIN);
    pg::examine_variable(root.as_ptr().cast(), node.as_ptr().cast(), 0, &raw mut vd);
    let nd = pg::get_variable_numdistinct(&raw mut vd, &raw mut isdef);
    let ok_unique = unique_only == 0
        || (!vd.rel.is_null() && (vd.isunique || (nd >= (*vd.rel).tuples && !isdef)));
    if !vd.statsTuple.is_null() && ok_unique {
        for kind in [pg::STATISTIC_KIND_MCV as c_int, pg::STATISTIC_KIND_HISTOGRAM as c_int] {
            let mut sl = pg::AttStatsSlot::new_zeroed();
            if !pg::get_attstatsslot(&raw mut sl, vd.statsTuple, kind, 0, pg::ATTSTATSSLOT_VALUES as c_int) {
                continue;
            }
            for &raw in sift_pg_base::guard::opt_slice(sl.values, sl.nvalues.max(0) as usize) {
                let x = if v.vartype == INT2OID {
                    i64::from(raw as i16)
                } else if v.vartype == INT4OID || v.vartype == DATEOID {
                    i64::from(raw as i32)
                } else {
                    raw as i64
                };
                lo = lo.min(x);
                hi = hi.max(x);
            }
            pg::free_attstatsslot(&raw mut sl);
        }
    }
    release_var_stats(&vd);
    ApVariableRange { found: u64::from(lo <= hi), default_estimate: u64::from(isdef), lo, hi, distinct_count: nd }
});

pg_direct!(pub(crate) collate_is_c(oid: u32) -> bool => sift_pg_sys::version::collate_is_c(oid));
pg_direct!(pub(crate) ctype_is_c(oid: u32) -> bool => sift_pg_sys::version::ctype_is_c(oid));

pg_direct!(pub(crate) relid_is_sift_table(oid: u32) -> bool => {
    let tbl_am = (*externs::sift_catalog()).tbl_am;
    if tbl_am == 0 {
        return false;
    }
    let rel = pg::RelationIdGetRelation(oid);
    if rel.is_null() {
        return false;
    }
    let am = (*(*rel).rd_rel).relam;
    pg::RelationClose(rel);
    am == tbl_am
});

pg_direct!(pub(crate) pgstat_count_index_scan_raw(rel: Ptr) -> () => pg::pgstat_count_index_scan(rel.cast()));
pg_direct!(pub(crate) index_beginscan_raw(hp: Ptr, ix: Ptr, snap: *mut sift_abi::HostSnap, nkeys: c_int) -> Ptr => sift_pg_sys::version::begin_index_scan(hp.cast(), ix.cast(), snap.cast(), nkeys).cast());
pg_direct!(pub(crate) table_beginscan_raw(hp: Ptr, snap: *mut sift_abi::HostSnap, nkeys: c_int, keys: Ptr) -> Ptr => pg::table_beginscan(hp.cast(), snap.cast(), nkeys, keys.cast()).cast());
pg_plain!(pub(crate) index_scan_set_instrument_raw(sc: Ptr, ps: Ptr) -> () => sift_pg_sys::version::index_scan_set_instrument(sc.cast(), ps.cast()));
pg_direct!(pub(crate) rel_unique_bound_raw(root: *mut sift_abi::HostPlannerInfo, rel: *mut sift_abi::HostRelOptInfo) -> bool => sift_pg_sys::version::rel_unique_bound(root.cast(), rel.cast()));
pg_direct!(pub(crate) btree_strategies_raw(opno: u32) -> *mut sift_abi::PgList => sift_pg_sys::version::op_strategies(opno).cast());
pg_direct!(pub(crate) numeric_int8_raw(num: Ptr) -> (i64, bool) => sift_pg_sys::version::numeric_int8(num.cast()));
pg_direct!(pub(crate) att_notnull_validated_raw(relid: u32, att: i16) -> bool => sift_pg_sys::version::att_notnull_validated(relid, att));
pg_plain!(pub(crate) merge_outer_presorted_raw(m: ConstPtr) -> u64 => sift_pg_sys::version::merge_outer_presorted(m.cast()));

pg_direct!(pub(crate) pg_catalog_opname_raw(opno: u32, opfuncid: u32) -> *mut c_char => {
    if opno == 0 {
        return ptr::null_mut();
    }
    let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::OPEROID, opno as usize);
    if tup.is_null() {
        return ptr::null_mut();
    }
    let form = &*pg::GETSTRUCT::<pg::FormData_pg_operator>(tup);
    let code = if opfuncid != 0 { opfuncid } else { form.oprcode };
    let name = if code != 0 && (code < FIRST_GENBKI_OID || pg::get_func_namespace(code) == pg::PG_CATALOG_NAMESPACE as u32) {
        pg::pstrdup(form.oprname.data.as_ptr())
    } else {
        ptr::null_mut()
    };
    pg::ReleaseSysCache(tup);
    name
});

pg_plain!(pub(crate) stat_add_raw(stat: c_int, n: i64) -> () => {
    *(&raw mut sift_stat_v).add(stat as usize) += n;
    sift_pg_agg_exec::pipe::sql::sift_stats_share(stat, n);
});

pub(crate) fn budget_check_raw(bytes: u64, limit_kb: i64, what: &CStr, setting: &CStr) -> Result<(), SiftError> {
    if bytes > (limit_kb as u64) * 1024 {
        let what_s = what.to_string_lossy();
        let set_s = setting.to_string_lossy();
        let need_kb = (bytes + 1023) / 1024;
        return Err(SiftError::limit(
            format!("{what_s} needs {need_kb} kB, more than {set_s} ({limit_kb} kB)"),
            format!("Raise {set_s}."),
        ));
    }
    Ok(())
}
