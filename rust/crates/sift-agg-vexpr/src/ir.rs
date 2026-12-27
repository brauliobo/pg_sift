//! Opcode enum for vectorized arithmetic kernels (`SiftVecOpCode`).

/// Arithmetic opcode executed by vectorized expression kernels (`SiftVecOpCode`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VecOpCode {
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7,
    Mod = 8,
    Neg = 9,
    Abs = 10,
}
