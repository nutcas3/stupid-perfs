#![no_std]

//! An allocation-free framed RPC protocol with typestate lifecycle checks.

use core::marker::PhantomData;

const MAGIC: u8 = 0xD7;
const VERSION: u8 = 1;
const HEADER_LEN: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Hello = 1,
    HelloAck = 2,
    Request = 3,
    Response = 4,
    Close = 5,
}

impl TryFrom<u8> for FrameKind {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hello),
            2 => Ok(Self::HelloAck),
            3 => Ok(Self::Request),
            4 => Ok(Self::Response),
            5 => Ok(Self::Close),
            _ => Err(Error::UnknownKind),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BufferTooSmall,
    MalformedFrame,
    UnsupportedVersion,
    UnknownKind,
    UnexpectedFrame,
    NoPendingRequest,
    RequestPending,
    SequenceMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    pub kind: FrameKind,
    pub sequence: u16,
    pub payload: &'a [u8],
}

/// Encodes one frame into caller-owned storage and returns the encoded length.
pub fn encode_frame(
    kind: FrameKind,
    sequence: u16,
    payload: &[u8],
    output: &mut [u8],
) -> Result<usize, Error> {
    let payload_len = u16::try_from(payload.len()).map_err(|_| Error::BufferTooSmall)?;
    let total = HEADER_LEN
        .checked_add(payload.len())
        .ok_or(Error::BufferTooSmall)?;
    if output.len() < total {
        return Err(Error::BufferTooSmall);
    }
    output[0] = MAGIC;
    output[1] = VERSION;
    output[2] = kind as u8;
    output[3..5].copy_from_slice(&sequence.to_le_bytes());
    output[5..7].copy_from_slice(&payload_len.to_le_bytes());
    output[HEADER_LEN..total].copy_from_slice(payload);
    Ok(total)
}

/// Parses exactly one frame. Trailing bytes are rejected rather than ignored.
pub fn decode_frame(input: &[u8]) -> Result<Packet<'_>, Error> {
    if input.len() < HEADER_LEN || input[0] != MAGIC {
        return Err(Error::MalformedFrame);
    }
    if input[1] != VERSION {
        return Err(Error::UnsupportedVersion);
    }
    let kind = FrameKind::try_from(input[2])?;
    let sequence = u16::from_le_bytes([input[3], input[4]]);
    let payload_len = u16::from_le_bytes([input[5], input[6]]) as usize;
    if input.len() != HEADER_LEN + payload_len {
        return Err(Error::MalformedFrame);
    }
    Ok(Packet {
        kind,
        sequence,
        payload: &input[HEADER_LEN..],
    })
}

pub struct Disconnected;
pub struct Handshaking;
pub struct Established;
pub struct Closed;

/// A connection in a compile-time lifecycle state.
///
/// A disconnected connection cannot send requests:
///
/// ```compile_fail
/// use typestate_protocol::Connection;
/// let mut bytes = [0u8; 16];
/// let disconnected = Connection::new();
/// disconnected.request(b"invalid", &mut bytes);
/// ```
pub struct Connection<State> {
    next_sequence: u16,
    pending_sequence: Option<u16>,
    _state: PhantomData<State>,
}

/// A failed close returns the still-established connection so callers can
/// accept an outstanding response or retry with a larger output buffer.
pub struct CloseError {
    pub connection: Connection<Established>,
    pub error: Error,
}

impl core::fmt::Debug for CloseError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("CloseError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl Connection<Disconnected> {
    pub const fn new() -> Self {
        Self {
            next_sequence: 0,
            pending_sequence: None,
            _state: PhantomData,
        }
    }

    pub fn begin_handshake(
        self,
        output: &mut [u8],
    ) -> Result<(Connection<Handshaking>, usize), Error> {
        let written = encode_frame(FrameKind::Hello, 0, &[], output)?;
        Ok((
            Connection {
                next_sequence: 1,
                pending_sequence: None,
                _state: PhantomData,
            },
            written,
        ))
    }
}

impl Default for Connection<Disconnected> {
    fn default() -> Self {
        Self::new()
    }
}

impl Connection<Handshaking> {
    pub fn accept(self, frame: &[u8]) -> Result<Connection<Established>, Error> {
        let packet = decode_frame(frame)?;
        if packet.kind != FrameKind::HelloAck || packet.sequence != 0 || !packet.payload.is_empty()
        {
            return Err(Error::UnexpectedFrame);
        }
        Ok(Connection {
            next_sequence: 1,
            pending_sequence: None,
            _state: PhantomData,
        })
    }
}

impl Connection<Established> {
    /// Sends one request. A response must be accepted before another request.
    pub fn request(&mut self, payload: &[u8], output: &mut [u8]) -> Result<usize, Error> {
        if self.pending_sequence.is_some() {
            return Err(Error::RequestPending);
        }
        let sequence = self.next_sequence;
        let written = encode_frame(FrameKind::Request, sequence, payload, output)?;
        self.pending_sequence = Some(sequence);
        self.next_sequence = self.next_sequence.wrapping_add(1);
        Ok(written)
    }

    pub fn accept_response<'a>(&mut self, frame: &'a [u8]) -> Result<Packet<'a>, Error> {
        let expected = self.pending_sequence.ok_or(Error::NoPendingRequest)?;
        let packet = decode_frame(frame)?;
        if packet.kind != FrameKind::Response {
            return Err(Error::UnexpectedFrame);
        }
        if packet.sequence != expected {
            return Err(Error::SequenceMismatch);
        }
        self.pending_sequence = None;
        Ok(packet)
    }

    pub fn close(self, output: &mut [u8]) -> Result<(Connection<Closed>, usize), CloseError> {
        if self.pending_sequence.is_some() {
            return Err(CloseError {
                connection: self,
                error: Error::RequestPending,
            });
        }
        let written = match encode_frame(FrameKind::Close, self.next_sequence, &[], output) {
            Ok(written) => written,
            Err(error) => {
                return Err(CloseError {
                    connection: self,
                    error,
                });
            }
        };
        Ok((
            Connection {
                next_sequence: self.next_sequence,
                pending_sequence: None,
                _state: PhantomData,
            },
            written,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_request_response_and_close() {
        let mut client_frame = [0u8; 32];
        let (handshaking, len) = Connection::new()
            .begin_handshake(&mut client_frame)
            .unwrap();
        assert_eq!(
            decode_frame(&client_frame[..len]).unwrap().kind,
            FrameKind::Hello
        );

        let mut server_frame = [0u8; 32];
        let len = encode_frame(FrameKind::HelloAck, 0, &[], &mut server_frame).unwrap();
        let mut established = handshaking.accept(&server_frame[..len]).unwrap();

        let len = established.request(b"ping", &mut client_frame).unwrap();
        let request_sequence = {
            let request = decode_frame(&client_frame[..len]).unwrap();
            assert_eq!(request.sequence, 1);
            assert_eq!(request.payload, b"ping");
            request.sequence
        };
        let close_error = match established.close(&mut client_frame) {
            Err(error) => error,
            Ok(_) => panic!("closing with an outstanding request must fail"),
        };
        assert_eq!(close_error.error, Error::RequestPending);
        let mut established = close_error.connection;
        assert_eq!(
            established.request(b"again", &mut client_frame),
            Err(Error::RequestPending)
        );

        let len = encode_frame(
            FrameKind::Response,
            request_sequence,
            b"pong",
            &mut server_frame,
        )
        .unwrap();
        assert_eq!(
            established
                .accept_response(&server_frame[..len])
                .unwrap()
                .payload,
            b"pong"
        );
        let close_error = match established.close(&mut []) {
            Err(error) => error,
            Ok(_) => panic!("an empty output buffer must fail"),
        };
        assert_eq!(close_error.error, Error::BufferTooSmall);
        let (_, len) = close_error.connection.close(&mut client_frame).unwrap();
        assert_eq!(
            decode_frame(&client_frame[..len]).unwrap().kind,
            FrameKind::Close
        );
    }

    #[test]
    fn malformed_and_wrong_sequence_frames_are_rejected() {
        let mut frame = [0u8; 16];
        assert_eq!(decode_frame(&frame[..3]), Err(Error::MalformedFrame));

        let (handshaking, _) = Connection::new().begin_handshake(&mut frame).unwrap();
        let mut ack = [0u8; 16];
        let len = encode_frame(FrameKind::HelloAck, 0, &[], &mut ack).unwrap();
        let mut established = handshaking.accept(&ack[..len]).unwrap();
        established.request(b"x", &mut frame).unwrap();
        let len = encode_frame(FrameKind::Response, 9, b"y", &mut ack).unwrap();
        assert_eq!(
            established.accept_response(&ack[..len]).unwrap_err(),
            Error::SequenceMismatch
        );
    }
}
