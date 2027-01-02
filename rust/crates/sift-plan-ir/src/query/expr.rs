//! Interned expressions.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::BitOr;
use std::rc::Rc;

use super::{RelSet, Value};

/// An expression of an [`Exprs`]. Two ids are equal exactly when PostgreSQL's `equal()` holds for the expressions.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct ExprId(u32);

/// Result type of an expression, with its type modifier and collation.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct ExprType {
    pub oid: u32,
    pub typmod: i32,
    pub collation: u32,
}

/// Properties of an expression or of any part of it.
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct Facts(u16);

impl Facts {
    pub const VOLATILE: Self = Self(1);
    /// Calls a function that is not immutable.
    pub const NOT_IMMUTABLE: Self = Self(1 << 1);
    pub const SUBPLAN: Self = Self(1 << 2);
    pub const PARAM: Self = Self(1 << 3);
    pub const AGGREGATE: Self = Self(1 << 4);
    pub const WINDOW: Self = Self(1 << 5);
    pub const RETURNS_SET: Self = Self(1 << 6);
    /// Uses a nondeterministic collation, as input or as result.
    pub const NONDETERMINISTIC: Self = Self(1 << 7);

    pub const fn has_any(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for Facts {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A column of a relation of the query.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct Column {
    pub rel: u32,
    pub att: i16,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum CallForm {
    Function,
    Operator,
    Distinct,
    NullIf,
}

/// A function or operator call. `function` is always resolved; `operator` is 0 for a plain function.
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub struct Call {
    pub form: CallForm,
    pub function: u32,
    pub operator: u32,
    pub input_collation: u32,
    pub args: Box<[ExprId]>,
}

/// A sort or distinct key of an aggregate: a position in its arguments.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct ArgKey {
    pub arg: u32,
    pub equality: u32,
    /// 0 when a distinct key is only hashed.
    pub less: u32,
    pub nulls_first: bool,
}

/// An aggregate of this query level without `WITHIN GROUP`.
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub struct Aggregate {
    pub function: u32,
    pub input_collation: u32,
    /// The arguments, then the columns that only `order` uses.
    pub args: Box<[ExprId]>,
    pub distinct: Box<[ArgKey]>,
    pub order: Box<[ArgKey]>,
    pub filter: Option<ExprId>,
    /// Written as `count(*)`.
    pub star: bool,
    pub variadic: bool,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum BoolOp {
    And,
    Or,
    Not,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum BoolTest {
    True,
    NotTrue,
    False,
    NotFalse,
    Unknown,
    NotUnknown,
}

#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum ParamKind {
    Extern,
    Exec,
}

/// How a cast was written. PostgreSQL's `equal()` ignores it, and so does this type's equality.
#[derive(Copy, Clone, Debug)]
pub enum CastForm {
    Cast,
    FunctionCall,
}

impl PartialEq for CastForm {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for CastForm {}

impl Hash for CastForm {
    fn hash<H: Hasher>(&self, _: &mut H) {}
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum Kind {
    Var {
        column: Column,
        level: u32,
        nulling: RelSet,
    },
    Const(Value),
    Param {
        kind: ParamKind,
        id: i32,
    },
    Call(Call),
    Aggregate(Aggregate),
    Bool(BoolOp, Box<[ExprId]>),
    NullTest {
        arg: ExprId,
        is_null: bool,
        row: bool,
    },
    BoolTest(ExprId, BoolTest),
    Case {
        arg: Option<ExprId>,
        whens: Box<[(ExprId, ExprId)]>,
        default: Option<ExprId>,
    },
    /// The value a `CASE arg WHEN` compares with.
    CaseArg,
    Coalesce(Box<[ExprId]>),
    /// A cast through the text form of the value.
    IoCast(ExprId, CastForm),
    /// A cast that keeps the bytes.
    Relabel(ExprId),
    /// Any other node. The reader gives equal nodes the same token.
    Other {
        token: u32,
        args: Box<[ExprId]>,
    },
}

impl Kind {
    pub fn children(&self) -> Vec<ExprId> {
        match self {
            Self::Var { .. } | Self::Const(_) | Self::Param { .. } | Self::CaseArg => Vec::new(),
            Self::NullTest { arg, .. } | Self::BoolTest(arg, _) | Self::IoCast(arg, _) | Self::Relabel(arg) => {
                vec![*arg]
            }
            Self::Bool(_, args) | Self::Coalesce(args) | Self::Other { args, .. } | Self::Call(Call { args, .. }) => {
                args.to_vec()
            }
            Self::Aggregate(aggregate) => aggregate.args.iter().copied().chain(aggregate.filter).collect(),
            Self::Case { arg, whens, default } => {
                arg.iter().copied().chain(whens.iter().flat_map(|&(when, then)| [when, then])).chain(*default).collect()
            }
        }
    }

    fn map_children(&self, mut f: impl FnMut(ExprId) -> ExprId) -> Self {
        let mut kind = self.clone();
        match &mut kind {
            Self::Var { .. } | Self::Const(_) | Self::Param { .. } | Self::CaseArg => {}
            Self::NullTest { arg, .. } | Self::BoolTest(arg, _) | Self::IoCast(arg, _) | Self::Relabel(arg) => {
                *arg = f(*arg)
            }
            Self::Bool(_, args) | Self::Coalesce(args) | Self::Other { args, .. } | Self::Call(Call { args, .. }) => {
                args.iter_mut().for_each(|arg| *arg = f(*arg));
            }
            Self::Aggregate(aggregate) => {
                aggregate.args.iter_mut().chain(&mut aggregate.filter).for_each(|arg| *arg = f(*arg));
            }
            Self::Case { arg, whens, default } => {
                arg.iter_mut().for_each(|arg| *arg = f(*arg));
                for (when, then) in whens {
                    (*when, *then) = (f(*when), f(*then));
                }
                default.iter_mut().for_each(|default| *default = f(*default));
            }
        }
        kind
    }
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct Key {
    kind: Kind,
    ty: ExprType,
}

#[derive(Debug)]
struct Entry {
    key: Rc<Key>,
    /// Facts of the node itself.
    own: Facts,
    /// Facts of the node and everything below it.
    all: Facts,
    rels: RelSet,
    /// The expression this one was made from by replacing parts.
    origin: Option<ExprId>,
}

/// The expressions of one query.
#[derive(Default, Debug)]
pub struct Exprs {
    entries: Vec<Entry>,
    ids: HashMap<Rc<Key>, ExprId, sift_abi::hash::FxBuildHasher>,
}

impl Exprs {
    /// Adds an expression whose parts are already here. `own` holds the facts of the node itself.
    pub fn add(&mut self, kind: Kind, ty: ExprType, own: Facts) -> ExprId {
        let key = Rc::new(Key { kind, ty });
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let mut rels = match &key.kind {
            Kind::Var { column, level: 0, .. } => RelSet::single(column.rel),
            _ => RelSet::default(),
        };
        let mut all = own;
        for child in key.kind.children() {
            all = all | self.entry(child).all;
            rels.union_with(&self.entry(child).rels);
        }
        let id = ExprId(self.entries.len() as u32);
        self.ids.insert(Rc::clone(&key), id);
        self.entries.push(Entry { key, own, all, rels, origin: None });
        id
    }

    pub fn constant(&mut self, value: Value, ty: ExprType) -> ExprId {
        self.add(Kind::Const(value), ty, Facts::default())
    }

    pub fn kind(&self, id: ExprId) -> &Kind {
        &self.entry(id).key.kind
    }

    pub fn ty(&self, id: ExprId) -> ExprType {
        self.entry(id).key.ty
    }

    /// Facts of the node itself.
    pub fn own_facts(&self, id: ExprId) -> Facts {
        self.entry(id).own
    }

    /// The expression whose parts [`Exprs::replace`] exchanged to make this one. It has the same shape.
    pub fn origin(&self, id: ExprId) -> Option<ExprId> {
        self.entry(id).origin
    }

    /// Facts of the node and everything below it.
    pub fn facts(&self, id: ExprId) -> Facts {
        self.entry(id).all
    }

    /// Relations of this query level the expression reads.
    pub fn rels(&self, id: ExprId) -> &RelSet {
        &self.entry(id).rels
    }

    pub fn strip_relabel(&self, mut id: ExprId) -> ExprId {
        while let Kind::Relabel(arg) = self.kind(id) {
            id = *arg;
        }
        id
    }

    pub fn as_const(&self, id: ExprId) -> Option<&Value> {
        match self.kind(id) {
            Kind::Const(value) => Some(value),
            _ => None,
        }
    }

    /// The column an expression is, when it is a plain column of this query level.
    pub fn as_column(&self, id: ExprId) -> Option<Column> {
        match self.kind(id) {
            Kind::Var { column, level: 0, .. } => Some(*column),
            _ => None,
        }
    }

    pub fn as_call(&self, id: ExprId) -> Option<&Call> {
        match self.kind(id) {
            Kind::Call(call) => Some(call),
            _ => None,
        }
    }

    /// Rebuilds `id` with every part for which `with` returns an expression replaced by it.
    pub fn replace(&mut self, id: ExprId, with: &mut impl FnMut(&Self, ExprId) -> Option<ExprId>) -> ExprId {
        if let Some(new) = with(self, id) {
            return new;
        }
        let key = Rc::clone(&self.entry(id).key);
        let own = self.own_facts(id);
        let kind = key.kind.map_children(|child| self.replace(child, with));
        if kind == key.kind {
            return id;
        }
        let known = self.entries.len();
        let new = self.add(kind, key.ty, own);
        if self.entries.len() > known {
            self.entries[new.0 as usize].origin = Some(id);
        }
        new
    }

    fn entry(&self, id: ExprId) -> &Entry {
        &self.entries[id.0 as usize]
    }
}
