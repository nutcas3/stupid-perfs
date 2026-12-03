# Type-State Binary Protocol

An experimental, allocation-free binary RPC framing library. Rust typestates
encode the local connection lifecycle, while peer-controlled frame contents
and sequence numbers are checked at runtime.

The crate implements a small custom protocol; it is not a TCP/IP stack.

## Features

- `#![no_std]` core with no third-party dependencies.
- Caller-owned input and output buffers; frame payloads are borrowed.
- A seven-byte frame header with magic, version, kind, sequence number, and
  payload length.
- Compile-time lifecycle states: `Disconnected`, `Handshaking`, `Established`,
  and `Closed`.
- One outstanding request at a time; responses must match the pending
  sequence number.
- Close errors return the still-established connection, including when a
  request is pending or the output buffer is too small.

## Quick Start

Add the crate as a path dependency:

```toml
[dependencies]
typestate-protocol = { path = "../typestate-protocol" }
```

The client handshake and request flow looks like this:

```rust
use typestate_protocol::{
    encode_frame, Connection, Error, FrameKind,
};

fn exchange() -> Result<(), Error> {
    let mut tx = [0_u8; 128];
    let (handshaking, hello_len) =
        Connection::new().begin_handshake(&mut tx)?;
    let _hello_bytes = &tx[..hello_len];

    // A transport would deliver this ACK from the peer.
    let mut rx = [0_u8; 32];
    let ack_len = encode_frame(FrameKind::HelloAck, 0, &[], &mut rx)?;
    let mut established = handshaking.accept(&rx[..ack_len])?;

    let request_len = established.request(b"ping", &mut tx)?;
    let _request_bytes = &tx[..request_len];
    let response_len = encode_frame(FrameKind::Response, 1, b"pong", &mut rx)?;
    let response = established.accept_response(&rx[..response_len])?;
    assert_eq!(response.payload, b"pong");

    let (_closed, close_len) = established.close(&mut tx).map_err(|failure| failure.error)?;
    let _close_bytes = &tx[..close_len];
    Ok(())
}
```

The example uses `encode_frame` to stand in for a remote peer. The library
does not provide sockets, a transport driver, or a server implementation.

## Wire Format

All multi-byte integers are little-endian. A frame is encoded as:

| Offset | Size | Meaning |
| --- | ---: | --- |
| 0 | 1 | Magic byte `0xD7` |
| 1 | 1 | Protocol version `1` |
| 2 | 1 | Frame kind |
| 3 | 2 | Sequence number |
| 5 | 2 | Payload length in bytes |
| 7 | variable | Payload |

Frame kinds are `Hello` (1), `HelloAck` (2), `Request` (3), `Response` (4),
and `Close` (5). Payload length is limited to `u16::MAX`; the caller must also
provide an output slice large enough for the complete frame.

`decode_frame` parses exactly one frame and rejects trailing bytes. A stream
transport should accumulate a complete frame before calling it.

## API and State Transitions

1. `Connection<Disconnected>::new()` creates a local disconnected endpoint.
2. `begin_handshake` emits `Hello` and yields `Connection<Handshaking>`.
3. `accept` checks a zero-sequence, empty `HelloAck` and yields
   `Connection<Established>`.
4. `request` emits a request and records its sequence. A second request is
   rejected until a matching response is accepted.
5. `accept_response` validates frame kind and sequence and returns a borrowed
   `Packet`.
6. `close` emits `Close` only when there is no pending request.

If `close` fails, `CloseError` contains both the error and the original
established connection. The caller can process a pending response or retry
with a larger output buffer.

Typestate protects local API usage; it cannot prove that a packet received
from the network is valid. Frame and sequence validation therefore remains
runtime work.

## Errors

`Error` distinguishes undersized buffers, malformed frames, unsupported
versions, unknown frame kinds, unexpected messages, pending/no-pending
requests, and sequence mismatches. `CloseError` wraps an `Error` and returns
the connection when close cannot proceed.

## Build and Test

Run from this directory:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests cover framing, handshake/request/response/close flow, malformed input,
sequence mismatch, pending-close behavior, and a compile-fail check that
prevents requests from the disconnected state.

## Current Limits

- No TCP/IP, sockets, server endpoint, retransmission, or stream reassembly.
- No authentication, encryption, integrity tag, or peer identity checks.
- Only one request may be outstanding.
- Sequence numbers are runtime values and wrap at `u16::MAX`.
- No negotiated payload limit beyond the frame's `u16` length and caller
  buffer size.
