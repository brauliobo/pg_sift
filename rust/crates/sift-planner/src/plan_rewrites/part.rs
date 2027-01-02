//! Partition planning: maps attribute numbers between partitions and their parents, collects the live leaf
//! partitions and finds one plan template that the sources of every leaf compile to.

use sift_abi::hash::FxBuildHasher;
use std::{collections::HashMap, ffi::CStr};

/// A live partition of a partitioned relation.
#[derive(Clone, Copy, Debug)]
pub enum Partition<R> {
    Leaf(R),
    Partitioned(R),
    Unsupported,
}

/// How a source reads its leaf.
#[derive(Clone, Copy, Debug)]
pub enum Scan<I> {
    Table,
    Index(I),
    Unusable,
}

/// The partitioned relations of a query and the sources of their leaves.
pub trait PartTree {
    type Error;
    type Rel: Copy;
    type Index: Copy;
    type Source: Copy;

    /// The partitioned parent of `rel` and its range table index.
    fn parent(&self, rel: Self::Rel) -> Result<(Self::Rel, u32), Self::Error>;
    /// The range table index and the last attribute number of `rel`.
    fn columns(&self, rel: Self::Rel) -> (u32, i16);
    /// For each column of the parent of `rel`, the column of `rel` that holds it.
    fn translated(&self, rel: Self::Rel) -> Result<impl Iterator<Item = Option<i16>>, Self::Error>;
    /// The live partitions of `rel`, or `None` when it has none to read.
    fn partitions(
        &self,
        rel: Self::Rel,
    ) -> Result<Option<impl Iterator<Item = Result<Partition<Self::Rel>, Self::Error>>>, Self::Error>;
    fn sources(&self, leaf: Self::Rel) -> Result<Vec<Self::Source>, Self::Error>;
    fn scan(&self, source: &Self::Source) -> Result<Scan<Self::Index>, Self::Error>;
    fn index_keys(&self, index: Self::Index) -> impl Iterator<Item = i16>;
    /// A copy of the index of `leaf` with the columns of `top`, or `None` when an expression reads another column.
    fn parent_index(
        &self,
        leaf: Self::Rel,
        top: u32,
        index: Self::Index,
        keys: &[i16],
    ) -> Result<Option<Self::Index>, Self::Error>;
    fn with_attnos(&self, source: Self::Source, attnos: Option<&[i16]>) -> Result<Self::Source, Self::Error>;
    fn with_index(&self, source: Self::Source, index: Self::Index) -> Self::Source;
}

/// The plan that a source is bound into.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Slot {
    First,
    Scratch,
}

/// Compiles partition sources for the template search.
pub trait PartTemplate {
    type Error;
    type Source: Copy;
    type Keys: Copy;
    type Layout: Copy;
    type Context;

    /// A context below the current one, deleted when dropped.
    fn context(&mut self, name: &'static CStr) -> Result<Self::Context, Self::Error>;
    fn in_context<R>(&mut self, cx: &Self::Context, body: impl FnOnce(&mut Self) -> R) -> R;
    fn reset(&mut self, cx: &mut Self::Context) -> Result<(), Self::Error>;
    /// Binds `source` into `slot`. Equal signatures with equal keys compile alike; `None` when it does not bind.
    fn signature(
        &mut self,
        source: &Self::Source,
        slot: Slot,
        pg_derive: bool,
    ) -> Result<Option<(Vec<u8>, Self::Keys)>, Self::Error>;
    fn copy_keys(&mut self, keys: Self::Keys) -> Result<Self::Keys, Self::Error>;
    fn same_keys(&self, a: Self::Keys, b: Self::Keys) -> Result<bool, Self::Error>;
    /// The layout of the plan bound in `slot`, or `None` when its source does not compile.
    fn compile(&mut self, source: &Self::Source, slot: Slot) -> Result<Option<Self::Layout>, Self::Error>;
    fn same_layout(&self, a: Self::Layout, b: Self::Layout) -> Result<bool, Self::Error>;
    fn same_definition(&self, a: &Self::Source, b: &Self::Source) -> Result<bool, Self::Error>;
    /// Installs the sources on the first plan, which lives in `cx`.
    fn set_parts(
        &mut self,
        template: &Self::Source,
        sources: &[Self::Source],
        attnos: &[i16],
        cx: Self::Context,
    ) -> Result<(), Self::Error>;
}

/// Whether a signature compiled to the layout of the template.
#[derive(Debug)]
pub struct PartSigCache<K> {
    entries: HashMap<Vec<u8>, Vec<(K, bool)>, FxBuildHasher>,
}

impl<K: Copy> Default for PartSigCache<K> {
    fn default() -> Self {
        Self { entries: HashMap::default() }
    }
}

impl<K: Copy> PartSigCache<K> {
    pub fn lookup<E>(&self, sig: &[u8], keys: K, same: impl Fn(K, K) -> Result<bool, E>) -> Result<Option<bool>, E> {
        for &(known, alike) in self.entries.get(sig).into_iter().flatten() {
            if same(known, keys)? {
                return Ok(Some(alike));
            }
        }
        Ok(None)
    }

    /// An empty signature is never cached.
    pub fn insert(&mut self, sig: Vec<u8>, keys: K, alike: bool) {
        if !sig.is_empty() {
            self.entries.entry(sig).or_default().push((keys, alike));
        }
    }
}

/// The order in which leaves are visited: the one that last missed the template first.
pub fn leaf_visit_index(miss: usize, step: usize) -> usize {
    if step == 0 {
        miss
    } else if step <= miss {
        step - 1
    } else {
        step
    }
}

/// The attribute of the partitioned parent `top` that column `attno` of `leaf` holds, or 0.
pub fn top_attno_of<T: PartTree>(tree: &T, leaf: T::Rel, top: u32, attno: i16) -> Result<i16, T::Error> {
    let (parent, relid) = tree.parent(leaf)?;
    let mapped = tree.translated(leaf)?.position(|column| column == Some(attno)).map_or(0, |i| i as i16 + 1);
    if mapped == 0 || relid == top { Ok(mapped) } else { top_attno_of(tree, parent, top, mapped) }
}

/// The column of `leaf` that holds attribute `attno` of the partitioned parent `top`, or 0.
pub fn leaf_attno_of<T: PartTree>(tree: &T, leaf: T::Rel, top: u32, mut attno: i16) -> Result<i16, T::Error> {
    let (parent, relid) = tree.parent(leaf)?;
    if relid != top {
        attno = leaf_attno_of(tree, parent, top, attno)?;
    }
    if attno == 0 {
        return Ok(0);
    }
    Ok(tree.translated(leaf)?.nth(attno as usize - 1).flatten().unwrap_or(0))
}

/// `index` of `leaf` with the columns of `top`, or `None` when a column is missing there.
pub fn index_as_parent<T: PartTree>(
    tree: &T,
    leaf: T::Rel,
    top: u32,
    index: T::Index,
) -> Result<Option<T::Index>, T::Error> {
    let mut keys = Vec::new();
    for key in tree.index_keys(index) {
        let mapped = top_attno_of(tree, leaf, top, key)?;
        if mapped == 0 && key != 0 {
            return Ok(None);
        }
        keys.push(mapped);
    }
    tree.parent_index(leaf, top, index, &keys)
}

/// The columns of `leaf` by those of `parent`, or `None` when they are the same.
pub fn table_attnos<T: PartTree>(tree: &T, leaf: T::Rel, parent: T::Rel) -> Result<Option<Vec<i16>>, T::Error> {
    let (top, max_attr) = tree.columns(parent);
    let attnos = (1..=max_attr).map(|a| leaf_attno_of(tree, leaf, top, a)).collect::<Result<Vec<_>, _>>()?;
    Ok((!attnos.iter().copied().eq(1..=max_attr)).then_some(attnos))
}

fn add_leaves<T: PartTree>(tree: &T, rel: T::Rel, leaves: &mut Vec<T::Rel>) -> Result<bool, T::Error> {
    let Some(partitions) = tree.partitions(rel)? else {
        return Ok(false);
    };
    for partition in partitions {
        match partition? {
            Partition::Leaf(leaf) => leaves.push(leaf),
            Partition::Partitioned(child) if add_leaves(tree, child, leaves)? => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// The live leaf partitions of `parent`, or none when one of them cannot be read.
pub fn live_leaves<T: PartTree>(tree: &T, parent: T::Rel) -> Result<Vec<T::Rel>, T::Error> {
    let mut leaves = Vec::new();
    Ok(if add_leaves(tree, parent, &mut leaves)? { leaves } else { Vec::new() })
}

/// The sources of `leaf` that can feed a plan over `parent`, described by its columns.
fn parent_sources<T: PartTree>(tree: &T, leaf: T::Rel, parent: T::Rel) -> Result<Vec<T::Source>, T::Error> {
    let mut kept = Vec::new();
    for source in tree.sources(leaf)? {
        match tree.scan(&source)? {
            Scan::Table => kept.push(tree.with_attnos(source, table_attnos(tree, leaf, parent)?.as_deref())?),
            Scan::Index(index) => {
                if let Some(index) = index_as_parent(tree, leaf, tree.columns(parent).0, index)? {
                    kept.push(tree.with_index(source, index));
                }
            }
            Scan::Unusable => {}
        }
    }
    Ok(kept)
}

struct Search<'a, H: PartTemplate> {
    cache: PartSigCache<H::Keys>,
    template: H::Source,
    layout: H::Layout,
    pg_derive: bool,
    attempt: &'a H::Context,
}

impl<H: PartTemplate> Search<'_, H> {
    fn compiles_alike(&mut self, host: &mut H, source: &H::Source) -> Result<bool, H::Error> {
        let Some((sig, keys)) = host.signature(source, Slot::Scratch, self.pg_derive)? else {
            return Ok(false);
        };
        if let Some(alike) = self.cache.lookup(&sig, keys, |a, b| host.same_keys(a, b))? {
            return Ok(alike);
        }
        let alike = match host.compile(source, Slot::Scratch)? {
            Some(layout) => host.same_layout(layout, self.layout)?,
            None => false,
        };
        let keys = host.in_context(self.attempt, |host| host.copy_keys(keys))?;
        self.cache.insert(sig, keys, alike);
        Ok(alike)
    }

    /// A source of a leaf that compiles like the template, trying those with its definition first.
    fn source_alike(
        &mut self,
        host: &mut H,
        sources: &[H::Source],
        scratch: &mut H::Context,
    ) -> Result<Option<H::Source>, H::Error> {
        for same_first in [true, false] {
            for source in sources {
                if host.same_definition(&self.template, source)? != same_first {
                    continue;
                }
                let alike = host.in_context(scratch, |host| self.compiles_alike(host, source))?;
                host.reset(scratch)?;
                if alike {
                    return Ok(Some(*source));
                }
            }
        }
        Ok(None)
    }
}

/// One source for each leaf that compiles like `template`, or `None` after recording the leaf that has none.
fn match_template<H: PartTemplate>(
    host: &mut H,
    leaf_sources: &[Vec<H::Source>],
    template: H::Source,
    pg_derive: bool,
    attempt: &H::Context,
    scratch: &mut H::Context,
    miss: &mut usize,
) -> Result<Option<Vec<H::Source>>, H::Error> {
    let Some((sig, keys)) = host.signature(&template, Slot::First, pg_derive)? else {
        return Ok(None);
    };
    let Some(layout) = host.compile(&template, Slot::First)? else {
        return Ok(None);
    };
    let mut search = Search { cache: PartSigCache::default(), template, layout, pg_derive, attempt };
    let keys = host.copy_keys(keys)?;
    search.cache.insert(sig, keys, true);
    let mut matched = vec![template; leaf_sources.len()];
    for step in 0..leaf_sources.len() {
        let leaf = leaf_visit_index(*miss, step);
        if leaf == 0 {
            continue;
        }
        let Some(source) = search.source_alike(host, &leaf_sources[leaf], scratch)? else {
            *miss = leaf;
            return Ok(None);
        };
        matched[leaf] = source;
    }
    Ok(Some(matched))
}

/// Compiles the first plan over all `leaves` of `parent`. Returns the context that holds their sources, which the
/// plan reads until the caller has retained what it needs.
pub fn compile_partitions<T, H>(
    tree: &T,
    host: &mut H,
    parent: T::Rel,
    leaves: &[T::Rel],
) -> Result<Option<H::Context>, T::Error>
where
    T: PartTree,
    H: PartTemplate<Source = T::Source, Error = T::Error>,
{
    if leaves.is_empty() || leaves.len() > usize::from(u16::MAX) {
        return Ok(None);
    }
    let sources_cx = host.context(c"sift agg partition sources")?;
    let usable = |&leaf| parent_sources(tree, leaf, parent).map(|kept| (!kept.is_empty()).then_some(kept));
    let Some(leaf_sources) =
        host.in_context(&sources_cx, |_| leaves.iter().map(usable).collect::<Result<Option<Vec<_>>, _>>())?
    else {
        return Ok(None);
    };
    let mut attempt = host.context(c"sift agg partition plan")?;
    let mut scratch = host.context(c"sift agg partition leaf")?;
    let mut miss = 0;
    for pg_derive in [false, true] {
        for &template in &leaf_sources[0] {
            let matched = host.in_context(&attempt, |host| {
                match_template(host, &leaf_sources, template, pg_derive, &attempt, &mut scratch, &mut miss)
            })?;
            let Some(matched) = matched else {
                host.reset(&mut attempt)?;
                continue;
            };
            let (top, max_attr) = tree.columns(parent);
            let attnos = leaves
                .iter()
                .flat_map(|&leaf| (1..=max_attr).map(move |a| leaf_attno_of(tree, leaf, top, a)))
                .collect::<Result<Vec<_>, _>>()?;
            host.set_parts(&template, &matched, &attnos, attempt)?;
            return Ok(Some(sources_cx));
        }
    }
    Ok(None)
}
