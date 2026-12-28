//! Walkers over PostgreSQL expression and query trees: parameters, column and outer references,
//! strictness and row-level security.

pub(crate) use crate::expr_plan::TAG_PHV;
pub use crate::pg::{TAG_PARAM, TAG_VAR};
use sift_host::SiftError;

pub(crate) const TAG_AGGREF: u64 = 12;
pub const TAG_QUERY: u64 = 17;
pub(crate) const TAG_GROUPING: u64 = 23;
pub const TAG_RTE: u64 = 25;
pub(crate) const TAG_JSON_EXPR: u64 = 31;
pub(crate) const TAG_COERCE_DOMAIN: u64 = 32;

/// Which entries of a query tree a walk visits besides its expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryWalk {
    All,
    RtesBefore,
    Expressions,
}

/// A range table entry that reads a CTE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CteRef {
    pub levels_up: u32,
    pub self_reference: bool,
}

/// One entry of a query's range table, as the row-security walk sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RteSecurity {
    pub secured: bool,
    pub subquery: u64,
}

pub trait TreeHost {
    fn tag(&self, node: u64) -> Result<u64, SiftError>;
    /// The children of an expression; none for a list of constants.
    fn children(&self, node: u64) -> Result<sift_host::StackVec<u64, 16>, SiftError>;
    fn any_child(
        &self,
        node: u64,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        any_of(self.children(node)?, found)
    }
    fn query_children(&self, query: u64, walk: QueryWalk) -> Result<Vec<u64>, SiftError>;
    fn any_query_child(
        &self,
        query: u64,
        walk: QueryWalk,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        any_of(self.query_children(query, walk)?, found)
    }
    fn param_kind(&self, param: u64) -> Result<u32, SiftError>;
    /// `varlevelsup`, `agglevelsup` or `phlevelsup` of the node.
    fn levels_up(&self, node: u64) -> Result<u32, SiftError>;
    fn cte_ref(&self, rte: u64) -> Result<Option<CteRef>, SiftError>;
    fn parent_root(&self, root: u64) -> Result<u64, SiftError>;
    fn root_parse(&self, root: u64) -> Result<u64, SiftError>;
    fn has_row_security(&self, query: u64) -> Result<bool, SiftError>;
    fn rte_security(&self, query: u64) -> Result<Vec<RteSecurity>, SiftError>;
    fn any_rte_security(
        &self,
        query: u64,
        mut found: impl FnMut(RteSecurity) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        for rte in self.rte_security(query)? {
            if found(rte)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn cte_queries(&self, query: u64) -> Result<Vec<u64>, SiftError>;
    fn any_cte_query(
        &self,
        query: u64,
        found: impl FnMut(u64) -> Result<bool, SiftError>,
    ) -> Result<bool, SiftError> {
        any_of(self.cte_queries(query)?, found)
    }
    fn has_sublinks(&self, query: u64) -> Result<bool, SiftError>;
}

pub(crate) fn any_of(
    nodes: impl IntoIterator<Item = u64>,
    mut found: impl FnMut(u64) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    for node in nodes {
        if found(node)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a plain expression walk looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seek {
    /// A parameter of the kind, also in nested queries when `into_queries`.
    ParamOfKind {
        kind: u32,
        into_queries: bool,
    },
    AnyParam,
    /// A column of the query's own level.
    LocalVar,
    /// A node `contain_nonstrict_functions` takes for strict.
    HiddenNonStrict,
}

pub fn contains(host: &impl TreeHost, node: u64, seek: Seek) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    let tag = host.tag(node)?;
    match seek {
        Seek::ParamOfKind { kind, .. } if tag == TAG_PARAM => {
            return Ok(host.param_kind(node)? == kind);
        }
        Seek::AnyParam if tag == TAG_PARAM => return Ok(true),
        Seek::LocalVar if tag == TAG_VAR => return Ok(host.levels_up(node)? == 0),
        Seek::HiddenNonStrict if matches!(tag, TAG_JSON_EXPR | TAG_COERCE_DOMAIN) => {
            return Ok(true);
        }
        Seek::ParamOfKind {
            into_queries: true, ..
        } if tag == TAG_QUERY => {
            return host.any_query_child(node, QueryWalk::All, |child| contains(host, child, seek));
        }
        _ => {}
    }
    host.any_child(node, |child| contains(host, child, seek))
}

/// Walks for a reference to something above `depth` levels of sub-selects.
#[derive(Clone, Copy, Debug)]
pub struct OuterRefs {
    pub root: u64,
    pub depth: u32,
}

impl OuterRefs {
    pub fn in_node(&mut self, host: &impl TreeHost, node: u64) -> Result<bool, SiftError> {
        if node == 0 {
            return Ok(false);
        }
        match host.tag(node)? {
            TAG_VAR => return Ok(host.levels_up(node)? > self.depth),
            TAG_AGGREF | TAG_GROUPING | TAG_PHV if host.levels_up(node)? > self.depth => {
                return Ok(true);
            }
            TAG_RTE => return self.in_cte_read(host, node),
            TAG_QUERY => {
                self.depth += 1;
                let found = self.in_query(host, node)?;
                self.depth -= 1;
                return Ok(found);
            }
            _ => {}
        }
        host.any_child(node, |child| self.in_node(host, child))
    }

    pub fn in_query(&mut self, host: &impl TreeHost, query: u64) -> Result<bool, SiftError> {
        host.any_query_child(query, QueryWalk::RtesBefore, |child| {
            self.in_node(host, child)
        })
    }

    fn in_cte_read(&self, host: &impl TreeHost, rte: u64) -> Result<bool, SiftError> {
        let Some(cte) = host.cte_ref(rte)? else {
            return Ok(false);
        };
        if cte.levels_up <= self.depth {
            return Ok(false);
        }
        let mut owner = self.root;
        let mut up = cte.levels_up - self.depth;
        while up > 0 && owner != 0 {
            owner = host.parent_root(owner)?;
            up -= 1;
        }
        if owner == 0 {
            return Ok(true);
        }
        if host.parent_root(owner)? == 0 {
            return Ok(false);
        }
        OuterRefs {
            root: owner,
            depth: 0,
        }
        .in_query(host, host.root_parse(owner)?)
    }
}

/// A policy or security barrier applies to the query, its sub-selects, CTEs or sub-links.
pub fn query_has_rls(host: &impl TreeHost, query: u64) -> Result<bool, SiftError> {
    if host.has_row_security(query)? {
        return Ok(true);
    }
    if host.any_rte_security(query, |rte| {
        Ok(rte.secured || (rte.subquery != 0 && query_has_rls(host, rte.subquery)?))
    })? {
        return Ok(true);
    }
    if host.any_cte_query(query, |cte| query_has_rls(host, cte))? {
        return Ok(true);
    }
    if !host.has_sublinks(query)? {
        return Ok(false);
    }
    host.any_query_child(query, QueryWalk::Expressions, |child| {
        sublinks_have_rls(host, child)
    })
}

fn sublinks_have_rls(host: &impl TreeHost, node: u64) -> Result<bool, SiftError> {
    if node == 0 {
        return Ok(false);
    }
    match host.tag(node)? {
        TAG_QUERY => return query_has_rls(host, node),
        TAG_VAR | 2 | 15 | 35 | 36 | 37 => {
            return Ok(false);
        }
        _ => {}
    }
    host.any_child(node, |child| sublinks_have_rls(host, child))
}
