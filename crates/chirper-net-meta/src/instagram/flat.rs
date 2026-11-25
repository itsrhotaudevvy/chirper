//! The FlatBuffers `Response` envelope of Instagram's mobile realtime frames.
//!
//! Reads only the two slots of `Response` in `pkg/instameow/flatbuffer/lightspeed_generated.go`
//! (AGPL-3.0, mautrix-meta): slot 0 is the `uint16` request id, slot 1 the byte vector payload. Every
//! offset is checked against the buffer, so a malformed frame is a protocol error.

use chirper_bridge::Error;

/// A decoded `Response`: the request id it answers and the protobuf payload inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response<'a> {
    pub request_id: u16,
    pub payload: &'a [u8],
}

fn protocol(message: &str) -> Error {
    Error::Protocol(format!("flatbuffers: {message}"))
}

fn u16_at(buffer: &[u8], at: usize) -> Result<u16, Error> {
    let bytes = buffer
        .get(at..at + 2)
        .ok_or_else(|| protocol("read past the end"))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(buffer: &[u8], at: usize) -> Result<u32, Error> {
    let bytes = buffer
        .get(at..at + 4)
        .ok_or_else(|| protocol("read past the end"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn i32_at(buffer: &[u8], at: usize) -> Result<i32, Error> {
    Ok(u32_at(buffer, at)? as i32)
}

/// The position of field `slot` of the table at `table`, or `None` when the field is absent.
fn field(buffer: &[u8], table: usize, slot: usize) -> Result<Option<usize>, Error> {
    let soffset = i32_at(buffer, table)?;
    let vtable = table
        .checked_add_signed(-isize::try_from(soffset).map_err(|_| protocol("bad vtable offset"))?)
        .ok_or_else(|| protocol("vtable outside the buffer"))?;
    let vtable_size = usize::from(u16_at(buffer, vtable)?);
    let entry = 4 + 2 * slot;
    if entry + 2 > vtable_size {
        return Ok(None);
    }
    let offset = usize::from(u16_at(buffer, vtable + entry)?);
    if offset == 0 {
        Ok(None)
    } else {
        Ok(Some(table + offset))
    }
}

/// Decode the root `Response` of a buffer.
pub fn decode(buffer: &[u8]) -> Result<Response<'_>, Error> {
    let root = u32_at(buffer, 0)? as usize;
    let request_id = match field(buffer, root, 0)? {
        Some(at) => u16_at(buffer, at)?,
        None => 0,
    };
    let payload = match field(buffer, root, 1)? {
        Some(at) => {
            let vector = at + u32_at(buffer, at)? as usize;
            let length = u32_at(buffer, vector)? as usize;
            let start = vector + 4;
            buffer
                .get(start..start + length)
                .ok_or_else(|| protocol("payload vector is truncated"))?
        }
        None => &[],
    };
    Ok(Response {
        request_id,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Produced by the reference's generated `ResponseAddRequestId(4)` and `ResponseAddPayload`.
    const VECTOR: &str = "0c00000008000c000a0004000800000008000000000004009300000012080a0608011005180912631a610801125d5b7b2264617461223a7b22736c6964655f64656c74615f70726f636573736f72223a5b7b225f5f747970656e616d65223a22536c696465555150504e6f4f704d75746174696f6e222c2275715f7365715f6964223a2239227d5d7d7d5d12022200120a2a0808021204626f6f6d1a120801100118072201612a016230023803402a00";

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn the_reference_response_yields_its_request_id_and_payload() {
        let buffer = bytes(VECTOR);
        let response = decode(&buffer).expect("decodes");
        assert_eq!(response.request_id, 4);
        // The payload is the same protobuf the protobuf vector in `proto.rs` starts with.
        assert_eq!(response.payload[..4], [0x12, 0x08, 0x0a, 0x06]);
        assert_eq!(response.payload.len(), 0x93);
    }

    #[test]
    fn truncated_or_out_of_range_offsets_are_protocol_errors() {
        let buffer = bytes(VECTOR);
        for cut in [3, 10, 20, 60] {
            assert!(
                matches!(decode(&buffer[..cut]), Err(Error::Protocol(_))),
                "cut at {cut}"
            );
        }
        let mut bogus = buffer.clone();
        bogus[0..4].copy_from_slice(&0x7fff_ffff_u32.to_le_bytes());
        assert!(matches!(decode(&bogus), Err(Error::Protocol(_))));
    }
}
