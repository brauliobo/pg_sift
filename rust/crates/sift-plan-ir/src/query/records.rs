//! Decoded node records shared by the CTE readers and the plan rewrites.

use core::fmt::Debug;

/// An opaque node, list or bitmap handle of the host; its default value means "absent".
pub trait Handle: Copy + Default + Eq + Debug {
    fn is_null(self) -> bool {
        self == Self::default()
    }
}

impl<T: Copy + Default + Eq + Debug> Handle for T {}

#[derive(Copy, Clone, Debug, Default)]
pub struct NodeInfo<N> {
    pub tag: u64,
    pub node: N,
}

impl<N> NodeInfo<N> {
    pub fn map<M>(self, mut f: impl FnMut(N) -> M) -> NodeInfo<M> {
        NodeInfo { node: f(self.node), tag: self.tag }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct QueryHead<N> {
    pub flags: u64,
    pub rtable: N,
    pub jointree: N,
    pub tlist: N,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct QueryTail<N> {
    pub setops: N,
    pub ctes: N,
    pub having: N,
    pub sort: N,
}

/// `flags` carries the kind in its low nibble; `payload` depends on the kind.
#[derive(Copy, Clone, Debug, Default)]
pub struct RteHead<N> {
    pub kind: u8,
    pub flags: u64,
    pub payload: N,
    pub ctelevelsup: u32,
    pub node: N,
}

impl<N> RteHead<N> {
    pub fn map<M>(self, mut f: impl FnMut(N) -> M) -> RteHead<M> {
        RteHead {
            payload: f(self.payload),
            node: f(self.node),
            kind: self.kind,
            flags: self.flags,
            ctelevelsup: self.ctelevelsup,
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CteHead<N> {
    pub flags: u64,
    pub query: N,
    pub refcount: u64,
    pub name: N,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FromHead<N> {
    pub list: N,
    pub quals: N,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct JoinHead<N> {
    pub kind: u8,
    pub larg: N,
    pub rarg: N,
    pub quals: N,
}

impl<N> JoinHead<N> {
    pub fn map<M>(self, mut f: impl FnMut(N) -> M) -> JoinHead<M> {
        JoinHead { larg: f(self.larg), rarg: f(self.rarg), quals: f(self.quals), kind: self.kind }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct JoinAlias {
    pub rtindex: u32,
    pub unaliased: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct SetHead<N> {
    pub union_all: bool,
    pub larg: N,
    pub rarg: N,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct TleHead<N> {
    pub expr: N,
    pub resno: i16,
    pub resjunk: bool,
    pub sortgroupref: u32,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct VarHead<N> {
    pub varno: u32,
    pub attno: i16,
    pub levelsup: u32,
    pub nullingrels: N,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ConstHead {
    pub is_null: bool,
    pub typid: u32,
    pub datum: u64,
    pub is_true: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct OpHead<N> {
    pub args: N,
    pub opno: u32,
    pub builtin: bool,
    pub hashjoin: bool,
}

impl<N> OpHead<N> {
    pub fn map<M>(self, mut f: impl FnMut(N) -> M) -> OpHead<M> {
        OpHead { args: f(self.args), opno: self.opno, builtin: self.builtin, hashjoin: self.hashjoin }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct FuncHead<N> {
    pub args: N,
    pub funcid: u32,
    pub retset: bool,
    pub jsonb_srf: bool,
}

impl<N> FuncHead<N> {
    pub fn map<M>(self, mut f: impl FnMut(N) -> M) -> FuncHead<M> {
        FuncHead { args: f(self.args), funcid: self.funcid, retset: self.retset, jsonb_srf: self.jsonb_srf }
    }
}
