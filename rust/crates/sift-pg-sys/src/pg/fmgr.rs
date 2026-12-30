use super::{Datum, FunctionCallInfo, NullableDatum};

of_live! {
    PG_GETARG_DATUM(frame: FunctionCallInfo, index: usize) -> Datum => (*argument(frame, index)).value;
}

#[inline(always)]
unsafe fn argument(frame: FunctionCallInfo, index: usize) -> *mut NullableDatum {
    // SAFETY: the caller names an argument of the frame.
    unsafe { (&raw mut (*frame).args).cast::<NullableDatum>().add(index) }
}
