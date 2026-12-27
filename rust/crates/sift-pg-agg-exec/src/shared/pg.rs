use core::ffi::c_void;

#[derive(Default, Copy, Clone, Debug)]
pub struct CTgvIo {
    pub p: [*mut c_void; 6],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub f: [f64; 2],
    pub b: [bool; 6],
}

#[cfg(feature = "host-pg")]
impl CTgvIo {
    sift_pg_base::frame_pointers!();
    pub(crate) fn integers(mut self, values: &[i64]) -> Self {
        crate::common::copy_prefix(&mut self.i, values);
        self
    }
    pub(crate) fn unsigned(mut self, values: &[u64]) -> Self {
        crate::common::copy_prefix(&mut self.u, values);
        self
    }
    pub(crate) fn flags(mut self, values: &[bool]) -> Self {
        crate::common::copy_prefix(&mut self.b, values);
        self
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum VexprHostOp {
    Inspect = 1,
    InputInit = 2,
    VarInfo = 3,
    InputHolds = 4,
    DatumCopyVarlena = 5,
    NumericConst = 6,
    TextParts = 7,
    ParamEval = 8,
    ZoneResolve = 9,
    DateCoerced = 10,
    UnwrapConst = 11,
    ListNth = 12,
    CaseWhenNth = 13,
    ArrayUnpack = 14,
    QualPrepass = 15,
    TextConst = 16,
    CollInfo = 17,
    ExtPatText = 18,
    ExtNodeInfo = 19,
    ListLen = 20,
    InSetAddNum = 21,
    VexprFilter = 22,
    GroupOrderInit = 23,
    GroupOrderStep = 24,
    GroupOrderNextSlot = 25,
    GroupOrderEnd = 26,
    GroupOrderSpread = 27,
    GroupOrderSweep = 28,
    ExplainMeta = 29,
    InSetNumCopy = 30,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum TwoHostOp {
    List = 1,
    Bms = 2,
    Node = 3,
    Cat = 4,
    Plan = 5,
    Exec = 6,
    Extplan = 9,
    AggCall = 10,
    StateCss = 12,
}
