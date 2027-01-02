use super::{Datum, FunctionCallInfo, NullableDatum};

of_live! {
    PG_GETARG_DATUM(frame: FunctionCallInfo, index: usize) -> Datum =>
        (*(&raw mut (*frame).args).cast::<NullableDatum>().add(index)).value;
}
