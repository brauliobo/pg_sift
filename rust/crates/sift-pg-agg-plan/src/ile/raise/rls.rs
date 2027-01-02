//! Whether PostgreSQL hides rows or columns of what a query reads.

use super::{Entry, Found, Query};
use crate::abi::consts::RLS_ENABLED;
use crate::ile::key_rels::{Rel, Root, clauses};
use crate::ile::leaf;
use core::cell::RefCell;
use sift_host::StackVec;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::tree::reads_secured;
use sift_pg_sys::pg::{self as sys, RTEKind};

const RLS_NONE: u64 = 0;

type Reader = (u32, u32);

/// The answers for the relations and queries of a plan while it is emitted.
struct PlanCache {
    depth: u32,
    len: usize,
    qlen: usize,
    known: [(Reader, bool); 64],
    queries: [(usize, bool); 64],
}
sift_pg_base::pg_backend_local! {
    static PLAN_CACHE: RefCell<PlanCache> = const {
        RefCell::new(PlanCache { depth: 0, len: 0, qlen: 0, known: [((0, 0), false); 64], queries: [(0, false); 64] })
    };
}

pub(crate) struct RlsPlanScope;

impl RlsPlanScope {
    pub(crate) fn enter() -> Self {
        PLAN_CACHE.with_borrow_mut(|cache| cache.depth += 1);
        Self
    }
}
impl Drop for RlsPlanScope {
    fn drop(&mut self) {
        PLAN_CACHE.with_borrow_mut(|cache| {
            cache.depth -= 1;
            if cache.depth == 0 {
                cache.len = 0;
                cache.qlen = 0;
            }
        });
    }
}

fn has_policies(reader: Reader) -> Found {
    let known = PLAN_CACHE.with_borrow(|cache| {
        cache.known[..cache.len].iter().find(|(known, _)| *known == reader).map(|&(_, enabled)| enabled)
    });
    if let Some(enabled) = known {
        return Ok(enabled);
    }
    let enabled = leaf::row_security(u64::from(reader.0), u64::from(reader.1))? == RLS_ENABLED as u64;
    PLAN_CACHE.with_borrow_mut(|cache| {
        if cache.depth > 0 && cache.len < cache.known.len() {
            cache.known[cache.len] = (reader, enabled);
            cache.len += 1;
        }
    });
    Ok(enabled)
}

type Readers = StackVec<Reader, 16>;

fn is_secured_in(open: &mut Readers, query: Query<'_>, entry: Entry<'_>, for_invoker: bool) -> Found {
    if entry.security_barrier() || !entry.security_quals().is_empty() {
        return Ok(true);
    }
    if entry.rtekind() != RTEKind::RTE_RELATION {
        return Ok(false);
    }
    let permissions = (entry.perminfoindex() as usize).checked_sub(1).and_then(|at| query.rteperminfos().get(at));
    let owner = permissions
        .and_then(PgRef::cast::<sys::RTEPermissionInfo>)
        .map_or(0, PgRef::<sys::RTEPermissionInfo>::check_as_user);
    for user in [Some(owner), (for_invoker && owner != 0).then_some(0)].into_iter().flatten() {
        let reader = (entry.relid(), user);
        if !open.contains(&reader) {
            if has_policies(reader)? {
                return Ok(true);
            }
            open.push(reader);
        }
    }
    Ok(false)
}
/// Whether the entry of the query hides rows from its owner, or from the user who runs the query.
pub(in crate::ile) fn is_secured(query: Query<'_>, entry: Entry<'_>, for_invoker: bool) -> Found {
    is_secured_in(&mut Readers::new(), query, entry, for_invoker)
}
pub(in crate::ile) fn root_is_secured(root: Option<Root<'_>>, entry: Entry<'_>) -> Found {
    root.and_then(PgRef::<sys::PlannerInfo>::parse).map_or(Ok(true), |query| is_secured(query, entry, true))
}
/// Whether the query hides rows of a relation that it reads at any level.
pub(in crate::ile) fn query_is_secured(query: Query<'_>) -> Found {
    if query.has_row_security() {
        return Ok(true);
    }
    let key = query.as_ptr() as usize;
    let cached = PLAN_CACHE.with_borrow(|cache| {
        (cache.depth > 0)
            .then(|| cache.queries[..cache.qlen].iter().find(|&&(q, _)| q == key).map(|&(_, secured)| secured))
            .flatten()
    });
    if let Some(secured) = cached {
        return Ok(secured);
    }
    let mut open = Readers::new();
    let secured = reads_secured(query, &mut |query, entry| is_secured_in(&mut open, query, entry, true))?;
    PLAN_CACHE.with_borrow_mut(|cache| {
        if cache.depth > 0 && cache.qlen < cache.queries.len() {
            cache.queries[cache.qlen] = (key, secured);
            cache.qlen += 1;
        }
    });
    Ok(secured)
}
/// Whether every condition on the relation may run before the others.
pub(in crate::ile) fn is_open(root: Root<'_>, rel: Rel<'_>) -> Found {
    let secured = root.rte(rel.relid()).map_or(Ok(true), |entry| root_is_secured(Some(root), entry))?;
    Ok(!secured
        && root.qual_security_level() == 0
        && clauses(rel.baserestrictinfo()).all(|clause| clause.security_level() == 0))
}
pub(in crate::ile) fn relation_has_policies(relid: u32) -> Found {
    Ok(leaf::row_security(u64::from(relid), 0)? != RLS_NONE)
}
