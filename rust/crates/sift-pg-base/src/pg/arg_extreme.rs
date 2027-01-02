//! The state of `sift.arg_max` and `sift.arg_min`: the row that wins so far, in the memory of the aggregate.

use super::{PgError, PgMcxtGuard, SqlCall, alloc_typed_in, guard, sql_call::IntoDatum};
use core::cmp::Ordering;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_sys::pg::{self, Datum};

const VARLENA_HEADER: usize = size_of::<u32>();
const TYPES: usize = size_of::<[u32; 3]>();

/// A result of a type that only PostgreSQL knows.
#[derive(Clone, Copy, Debug)]
pub struct AnyDatum(Datum);

impl IntoDatum for AnyDatum {
    fn into_datum(self) -> Option<u64> {
        Some(self.0 as u64)
    }
}

#[derive(Clone, Copy)]
struct ArgType {
    oid: u32,
    len: i16,
    by_value: bool,
}

/// What a call site knows of its arguments. It lives as long as the call site.
struct Types {
    value: ArgType,
    order: ArgType,
    collation: u32,
    compare: pg::FmgrInfo,
}

#[derive(Clone, Copy)]
struct ArgRow {
    order: Datum,
    value: Option<Datum>,
}

struct State {
    types: *mut Types,
    best: ArgRow,
}

/// A new row: the winner is the one whose `order` compares as `wins` to the best so far.
pub fn advance(call: &SqlCall<'_>, wins: Ordering) -> Result<Option<AnyDatum>, PgError> {
    let memory = aggregate_memory(call)?;
    let state = state_of(call, 0);
    let Some(order) = call.datum(2) else { return Ok(state.map(to_datum)) };
    let row = ArgRow { order, value: call.datum(1) };
    match state {
        // SAFETY: `state` was allocated by `store` in the aggregate memory context.
        Some(state) => offer(unsafe { &mut *state }, memory, row, wins).map(Some),
        None => start(memory, call_types(call, None)?, row).map(Some),
    }
}

/// Joins the states of two processes. The first one wins a tie.
pub fn combine(call: &SqlCall<'_>, wins: Ordering) -> Result<Option<AnyDatum>, PgError> {
    let memory = aggregate_memory(call)?;
    // SAFETY: `other` and `state` were allocated by `store` in aggregate memory contexts.
    unsafe {
        match (state_of(call, 0), state_of(call, 1)) {
            (state, None) => Ok(state.map(to_datum)),
            (None, Some(other)) => start(memory, &*(*other).types, (*other).best).map(Some),
            (Some(state), Some(other)) => offer(&mut *state, memory, (*other).best, wins).map(Some),
        }
    }
}

/// The value of the winner. `None` is NULL.
pub fn finish(call: &SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    let Some(state) = state_of(call, 0) else { return Ok(None) };
    // SAFETY: `state` and its `types` were allocated by `store`/`call_types`.
    let copied = guard(|| unsafe { (*state).best.value.map(|value| (*(*state).types).value.copy(value)) })?;
    Ok(copied.map(AnyDatum))
}

/// The state as a `bytea` for another process of this query: the OIDs of `Types`, then both values.
pub fn serialize(call: &SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    let Some(state) = state_of(call, 0) else { return Ok(None) };
    // SAFETY: `state` is live; PostgreSQL writes as many bytes as it estimated.
    unsafe {
        let (types, best) = (&*(*state).types, (*state).best);
        guard(|| {
            let values = [(types.order, Some(best.order)), (types.value, best.value)];
            let size = values.iter().fold(VARLENA_HEADER + TYPES, |size, (of, datum)| size + of.space(*datum));
            let out = pg::palloc(size).cast::<u8>();
            out.cast::<u32>().write_unaligned((size as u32) << 2);
            let oids = [types.value.oid, types.order.oid, types.collation];
            out.add(VARLENA_HEADER).cast::<[u32; 3]>().write_unaligned(oids);
            let mut at = out.add(VARLENA_HEADER + TYPES).cast();
            for (of, datum) in values {
                pg::datumSerialize(datum.unwrap_or(0), datum.is_none(), of.by_value, c_int::from(of.len), &raw mut at);
            }
            Some(AnyDatum(out.expose_provenance()))
        })
    }
}

pub fn deserialize(call: &SqlCall<'_>) -> Result<Option<AnyDatum>, PgError> {
    let memory = aggregate_memory(call)?;
    let Some(bytes) = call.datum(0) else { return Ok(None) };
    // SAFETY: the argument is the bytea written by `serialize`.
    let (types, best) = unsafe {
        let body = guard(|| {
            let bytes = pg::pg_detoast_datum_packed(ptr::with_exposed_provenance_mut(bytes)).cast::<u8>();
            bytes.add(if *bytes & 1 == 1 { 1 } else { VARLENA_HEADER })
        })?;
        let types = call_types(call, Some(body.cast::<[u32; 3]>().read_unaligned()))?;
        let _memory = PgMcxtGuard::switch(memory.as_ptr());
        let best = guard(|| {
            let (mut at, mut is_null) = (body.add(TYPES).cast(), false);
            let order = pg::datumRestore(&raw mut at, &raw mut is_null);
            let value = pg::datumRestore(&raw mut at, &raw mut is_null);
            ArgRow { order, value: (!is_null).then_some(value) }
        })?;
        (ptr::from_ref(types).cast_mut(), best)
    };
    store(memory, State { types, best }).map(Some)
}

impl ArgType {
    fn copy(self, value: Datum) -> Datum {
        unsafe { pg::datumCopy(value, self.by_value, c_int::from(self.len)) }
    }

    fn space(self, value: Option<Datum>) -> usize {
        let len = c_int::from(self.len);
        unsafe { pg::datumEstimateSpace(value.unwrap_or(0), value.is_none(), self.by_value, len) }
    }

    fn free(self, value: Datum) {
        if !self.by_value {
            unsafe { pg::pfree(ptr::with_exposed_provenance_mut(value)) };
        }
    }
}

fn to_datum(state: *mut State) -> AnyDatum {
    AnyDatum(state.expose_provenance())
}

fn state_of(call: &SqlCall<'_>, index: usize) -> Option<*mut State> {
    call.datum(index).map(|state| ptr::with_exposed_provenance_mut(state))
}

fn aggregate_memory<'a>(call: &'a SqlCall<'_>) -> Result<&'a HostMemCtx, PgError> {
    let mut memory = ptr::null_mut();
    // SAFETY: it reads the running call, and writes one pointer to a live aggregate context.
    unsafe {
        if pg::AggCheckCallContext(call.as_ptr(), &raw mut memory) == 0 {
            return Err(SiftError::invariant("sift.arg_max: called outside an aggregate").into());
        }
        Ok(super::context(memory.cast()))
    }
}

fn copy_row(types: &Types, memory: &HostMemCtx, row: ArgRow) -> Result<ArgRow, PgError> {
    // SAFETY: `memory` is a live aggregate memory context.
    let _memory = unsafe { PgMcxtGuard::switch(memory.as_ptr()) };
    guard(|| ArgRow { order: types.order.copy(row.order), value: row.value.map(|value| types.value.copy(value)) })
}

fn store(memory: &HostMemCtx, state: State) -> Result<AnyDatum, PgError> {
    // SAFETY: `memory` is a live aggregate memory context.
    unsafe {
        let at = alloc_typed_in::<State>(memory.as_ptr(), 1, false)?;
        at.write(state);
        Ok(to_datum(at))
    }
}

fn start(memory: &HostMemCtx, types: &Types, row: ArgRow) -> Result<AnyDatum, PgError> {
    let best = copy_row(types, memory, row)?;
    store(memory, State { types: ptr::from_ref(types).cast_mut(), best })
}

fn offer(state: &mut State, memory: &HostMemCtx, row: ArgRow, wins: Ordering) -> Result<AnyDatum, PgError> {
    // SAFETY: `state.types` lives for the aggregate call site.
    unsafe {
        let types = &mut *state.types;
        let compared = guard(|| {
            pg::FunctionCall2Coll(&raw mut types.compare, types.collation, row.order, state.best.order) as i32
        })?;
        if compared.cmp(&0) == wins {
            let old = core::mem::replace(&mut state.best, copy_row(types, memory, row)?);
            guard(|| {
                types.order.free(old.order);
                old.value.into_iter().for_each(|value| types.value.free(value));
            })?;
        }
    }
    Ok(to_datum(ptr::from_mut(state)))
}

/// The types of this call site, found at its first call. `known` is value, order and collation.
fn call_types<'a>(call: &'a SqlCall<'_>, known: Option<[u32; 3]>) -> Result<&'a Types, PgError> {
    unsafe {
        let site = (*call.as_ptr()).flinfo;
        if !(*site).fn_extra.is_null() {
            return Ok(&*(*site).fn_extra.cast());
        }
        let [value, order, collation] = match known {
            Some(oids) => oids,
            None => guard(|| [pg::get_fn_expr_argtype(site, 1), pg::get_fn_expr_argtype(site, 2), call.collation()])?,
        };
        let found = guard(|| pg::lookup_type_cache(order, pg::TYPECACHE_CMP_PROC_FINFO as c_int))?;
        if (*found).cmp_proc_finfo.fn_oid == 0 {
            let name = crate::cstr::cstr_lossy(guard(|| pg::format_type_be(order))?);
            let message = format!("could not identify a comparison function for type {name}");
            return Err(SiftError::host_sqlstate(pg::ERRCODE_UNDEFINED_FUNCTION as u32, message).into());
        }
        let types = alloc_typed_in::<Types>((*site).fn_mcxt.cast(), 1, true)?;
        guard(|| {
            let of = |oid| {
                let (mut len, mut by_value) = (0, false);
                pg::get_typlenbyval(oid, &raw mut len, &raw mut by_value);
                ArgType { oid, len, by_value }
            };
            pg::fmgr_info_copy(&raw mut (*types).compare, &raw mut (*found).cmp_proc_finfo, (*site).fn_mcxt);
            (*types).value = of(value);
            (*types).order = of(order);
            (*types).collation = collation;
        })?;
        (*site).fn_extra = types.cast();
        Ok(&*types)
    }
}
