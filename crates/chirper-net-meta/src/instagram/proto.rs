//! The MDCore sync protobuf messages of Instagram's realtime stream, decoded by hand.
//!
//! Field numbers and types are from `pkg/instameow/mdCoreSync/MDCoreSync.proto` (AGPL-3.0,
//! mautrix-meta), a proto2 schema with only the fields this port reads. Unknown fields are skipped.
//! The vectors in the tests were produced by the reference's generated Go code.

use chirper_bridge::Error;

/// One decoded wire field: its number and value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wire<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

fn protocol(message: &str) -> Error {
    Error::Protocol(format!("mdcore: {message}"))
}

/// Read a base-128 varint, returning the value and the rest of the input.
fn varint(input: &[u8]) -> Result<(u64, &[u8]), Error> {
    let mut value = 0_u64;
    for (index, byte) in input.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, input.get(index + 1..).unwrap_or_default()));
        }
    }
    Err(protocol("varint is truncated or too long"))
}

/// Split a message into its fields, in order. Groups (wire types 3 and 4) are rejected.
pub fn fields(mut input: &[u8]) -> Result<Vec<(u32, Wire<'_>)>, Error> {
    let mut out = Vec::new();
    while !input.is_empty() {
        let (key, rest) = varint(input)?;
        let number = u32::try_from(key >> 3).map_err(|_| protocol("field number too large"))?;
        if number == 0 {
            return Err(protocol("field number zero"));
        }
        let (value, rest) = match key & 7 {
            0 => {
                let (value, rest) = varint(rest)?;
                (Wire::Varint(value), rest)
            }
            1 => {
                let bytes = rest
                    .get(..8)
                    .ok_or_else(|| protocol("fixed64 is truncated"))?;
                let mut array = [0_u8; 8];
                array.copy_from_slice(bytes);
                (Wire::Fixed64(u64::from_le_bytes(array)), &rest[8..])
            }
            2 => {
                let (length, rest) = varint(rest)?;
                let length = usize::try_from(length).map_err(|_| protocol("length too large"))?;
                let bytes = rest
                    .get(..length)
                    .ok_or_else(|| protocol("length-delimited field is truncated"))?;
                (Wire::Bytes(bytes), &rest[length..])
            }
            5 => {
                let bytes = rest
                    .get(..4)
                    .ok_or_else(|| protocol("fixed32 is truncated"))?;
                let mut array = [0_u8; 4];
                array.copy_from_slice(bytes);
                (Wire::Fixed32(u32::from_le_bytes(array)), &rest[4..])
            }
            other => return Err(protocol(&format!("unsupported wire type {other}"))),
        };
        out.push((number, value));
        input = rest;
    }
    Ok(out)
}

fn as_bytes<'a>(value: Wire<'a>) -> Option<&'a [u8]> {
    match value {
        Wire::Bytes(bytes) => Some(bytes),
        _ => None,
    }
}

fn as_i64(value: Wire<'_>) -> Option<i64> {
    match value {
        Wire::Varint(number) => Some(number as i64),
        _ => None,
    }
}

fn as_i32(value: Wire<'_>) -> Option<i32> {
    as_i64(value).map(|number| number as i32)
}

fn as_bool(value: Wire<'_>) -> Option<bool> {
    as_i64(value).map(|number| number != 0)
}

fn text(value: Wire<'_>) -> Option<String> {
    as_bytes(value).map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

/// `LSResponse`: the operations of one realtime frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LsResponse {
    pub operations: Vec<Operation>,
    pub transaction: Option<TransactionParams>,
}

/// `Operation`: the oneof of one realtime operation. The last field present wins, as in protobuf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Subscribe(OnIrisSubscribe),
    Resnapshot(OnResnapshot),
    /// The JSON of the mailbox deltas, see [`super::delta`].
    Delta(OnMailboxDelta),
    Noop,
    Failure(HandleSyncFailure),
    /// An operation kind this port does not know (the field number is kept).
    Unknown(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnIrisSubscribe {
    pub group_id: i32,
    pub subscribed_seq_id: i64,
    pub latest_seq_id: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnResnapshot {
    pub group_id: i32,
    pub error_message: String,
    pub error_type: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OnMailboxDelta {
    pub group_id: i32,
    pub delta: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandleSyncFailure {
    pub group_id: i32,
    pub error_message: String,
}

/// `TransactionParams`: the sync cursors that go with a batch of operations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransactionParams {
    pub use_transaction_logic: bool,
    pub group_id: i32,
    pub sync_epoch_id: i64,
    pub previous_cursor: String,
    pub next_cursor: String,
    pub sync_status: i32,
    pub sync_channel: i32,
    pub user_id: i64,
}

/// Decode an `LSResponse` from the protobuf layer of a realtime frame.
pub fn decode_response(bytes: &[u8]) -> Result<LsResponse, Error> {
    let mut response = LsResponse::default();
    for (number, value) in fields(bytes)? {
        match (number, value) {
            (2, Wire::Bytes(operation)) => response.operations.push(decode_operation(operation)?),
            (3, Wire::Bytes(transaction)) => {
                response.transaction = Some(decode_transaction(transaction)?)
            }
            _ => {}
        }
    }
    Ok(response)
}

fn decode_operation(bytes: &[u8]) -> Result<Operation, Error> {
    let mut operation = Operation::Unknown(0);
    for (number, value) in fields(bytes)? {
        operation = match (number, value) {
            (1, Wire::Bytes(inner)) => Operation::Subscribe(decode_subscribe(inner)?),
            (2, Wire::Bytes(inner)) => Operation::Resnapshot(decode_resnapshot(inner)?),
            (3, Wire::Bytes(inner)) => Operation::Delta(decode_delta(inner)?),
            (4, Wire::Bytes(_)) => Operation::Noop,
            (5, Wire::Bytes(inner)) => Operation::Failure(decode_failure(inner)?),
            (other, _) => Operation::Unknown(other),
        };
    }
    Ok(operation)
}

fn decode_subscribe(bytes: &[u8]) -> Result<OnIrisSubscribe, Error> {
    let mut out = OnIrisSubscribe::default();
    for (number, value) in fields(bytes)? {
        match number {
            1 => out.group_id = as_i32(value).unwrap_or_default(),
            2 => out.subscribed_seq_id = as_i64(value).unwrap_or_default(),
            3 => out.latest_seq_id = as_i64(value).unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

fn decode_resnapshot(bytes: &[u8]) -> Result<OnResnapshot, Error> {
    let mut out = OnResnapshot::default();
    for (number, value) in fields(bytes)? {
        match number {
            1 => out.group_id = as_i32(value).unwrap_or_default(),
            2 => out.error_message = text(value).unwrap_or_default(),
            3 => out.error_type = as_i32(value).unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

fn decode_delta(bytes: &[u8]) -> Result<OnMailboxDelta, Error> {
    let mut out = OnMailboxDelta::default();
    for (number, value) in fields(bytes)? {
        match number {
            1 => out.group_id = as_i32(value).unwrap_or_default(),
            2 => out.delta = text(value).unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

fn decode_failure(bytes: &[u8]) -> Result<HandleSyncFailure, Error> {
    let mut out = HandleSyncFailure::default();
    for (number, value) in fields(bytes)? {
        match number {
            1 => out.group_id = as_i32(value).unwrap_or_default(),
            2 => out.error_message = text(value).unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

fn decode_transaction(bytes: &[u8]) -> Result<TransactionParams, Error> {
    let mut out = TransactionParams::default();
    for (number, value) in fields(bytes)? {
        match number {
            1 => out.use_transaction_logic = as_bool(value).unwrap_or_default(),
            2 => out.group_id = as_i32(value).unwrap_or_default(),
            3 => out.sync_epoch_id = as_i64(value).unwrap_or_default(),
            4 => out.previous_cursor = text(value).unwrap_or_default(),
            5 => out.next_cursor = text(value).unwrap_or_default(),
            6 => out.sync_status = as_i32(value).unwrap_or_default(),
            7 => out.sync_channel = as_i32(value).unwrap_or_default(),
            8 => out.user_id = as_i64(value).unwrap_or_default(),
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Produced by the reference's `proto.Marshal` (see the module doc): one subscribe, one delta,
    /// one noop and one failure, plus transaction params.
    const VECTOR: &str = "12080a0608011005180912631a610801125d5b7b2264617461223a7b22736c6964655f64656c74615f70726f636573736f72223a5b7b225f5f747970656e616d65223a22536c696465555150504e6f4f704d75746174696f6e222c2275715f7365715f6964223a2239227d5d7d7d5d12022200120a2a0808021204626f6f6d1a120801100118072201612a016230023803402a";

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn the_reference_vector_decodes_every_operation_kind() {
        let response = decode_response(&bytes(VECTOR)).expect("decodes");
        assert_eq!(response.operations.len(), 4);
        assert_eq!(
            response.operations[0],
            Operation::Subscribe(OnIrisSubscribe {
                group_id: 1,
                subscribed_seq_id: 5,
                latest_seq_id: 9,
            })
        );
        let Operation::Delta(delta) = &response.operations[1] else {
            panic!("expected a delta");
        };
        assert_eq!(delta.group_id, 1);
        assert!(delta.delta.starts_with("[{\"data\""));
        assert!(delta.delta.contains("SlideUQPPNoOpMutation"));
        assert_eq!(response.operations[2], Operation::Noop);
        assert_eq!(
            response.operations[3],
            Operation::Failure(HandleSyncFailure {
                group_id: 2,
                error_message: "boom".to_owned(),
            })
        );
        assert_eq!(
            response.transaction,
            Some(TransactionParams {
                use_transaction_logic: true,
                group_id: 1,
                sync_epoch_id: 7,
                previous_cursor: "a".to_owned(),
                next_cursor: "b".to_owned(),
                sync_status: 2,
                sync_channel: 3,
                user_id: 42,
            })
        );
    }

    #[test]
    fn a_truncated_message_is_a_protocol_error() {
        let mut data = bytes(VECTOR);
        data.truncate(data.len() - 3);
        assert!(matches!(decode_response(&data), Err(Error::Protocol(_))));
    }

    #[test]
    fn malformed_varints_and_field_zero_are_rejected() {
        assert!(matches!(fields(&[0x80, 0x80]), Err(Error::Protocol(_))));
        assert!(matches!(fields(&[0x00, 0x01]), Err(Error::Protocol(_))));
        assert!(matches!(fields(&[0x0b]), Err(Error::Protocol(_))));
    }

    #[test]
    fn unknown_fields_are_skipped_and_negative_int32_round_trips() {
        // Field 9 varint 1 (unknown) then field 1 varint of -1 as a 10-byte int32 inside a delta.
        let inner = [
            0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
        ];
        let delta = decode_delta(&inner).expect("decodes");
        assert_eq!(delta.group_id, -1);
        assert!(fields(&[0x48, 0x01]).is_ok());
    }
}
