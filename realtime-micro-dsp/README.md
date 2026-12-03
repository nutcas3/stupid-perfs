# Real-Time Micro-DSP

A small `no_std` streaming primitive crate containing a fixed-capacity
single-producer/single-consumer (SPSC) ring buffer and a Q1.15 fixed-point
multiply.

It is a starting point for an embedded DSP pipeline, not a complete audio
engine. No target-specific latency guarantee has been measured.

## Features

- Bounded ring-buffer storage supplied inline as `[T; N]`.
- Separate producer and consumer endpoints obtained through `split`.
- Non-blocking `try_push` / `try_pop` operations using atomic indices.
- Full queues return the unqueued value; empty queues return `None`.
- Queued values are dropped when the ring buffer is dropped.
- `multiply_q15` performs rounded, saturating signed Q1.15 multiplication.
- Build-time requirement for target pointer-width atomics.

## Quick Start

Add the crate as a path dependency:

```toml
[dependencies]
realtime-micro-dsp = { path = "../realtime-micro-dsp" }
```

Create a queue and pass samples between its endpoints:

```rust
use realtime_micro_dsp::{multiply_q15, RingBuffer};

fn main() {
    let mut samples = RingBuffer::<i16, 64>::new();
    let (mut producer, mut consumer) = samples.split();

    producer.try_push(16_384).expect("queue has capacity");
    let sample = consumer.try_pop().expect("sample was just written");
    let half_gain = multiply_q15(sample, 16_384);
    assert_eq!(half_gain, 8_192);
}
```

`N` must be greater than zero; `RingBuffer::new` asserts this condition.
The ring buffer is SPSC: use exactly one producer and one consumer endpoint.

## API

### `RingBuffer<T, N>`

Stores `N` values in a fixed-size array. `split(&mut self)` creates the
producer and consumer handles, borrowing the ring for their lifetime.

### `Producer::try_push`

Writes one value and returns `Ok(())`. If the queue is full, returns
`Err(value)` so the caller retains ownership and can retry or handle overflow.
The method never waits for queue space.

### `Consumer::try_pop`

Returns the oldest queued value, or `None` if no value is available. The method
never waits for data.

### `multiply_q15`

Treats each `i16` as a signed Q1.15 number, multiplies in `i32`, rounds the
result, and saturates to the `i16` range.

## Concurrency and Target Notes

The queue uses `UnsafeCell<MaybeUninit<T>>` with acquire/release atomic index
updates. The unsafe `Sync` implementation relies on `split` providing one
exclusive producer endpoint and one exclusive consumer endpoint; keep that
SPSC ownership discipline.

The crate requires `target_has_atomic = "ptr"` (native pointer-width atomics).
It does not use an internal mutex, but atomic implementation details, scheduler
effects, cache behavior, and worst-case latency depend on the target. Passing
the host concurrency test is not a real-time certification.

No ESP32 variant, embedded target triple, or on-device cycle/latency benchmark
is configured yet. Select the exact chip, toolchain, sample format, block size,
and deadline before making performance claims.

## Build and Test

Run from this directory:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests cover full/empty behavior, wraparound, value destruction, Q1.15
rounding/saturation, and a concurrent 100,000-item producer/consumer ordering
stress test.

## Current Limits

- No audio device integration, callback scheduler, or telemetry source.
- No target-specific benchmarks, SIMD kernels, or cache-alignment tuning.
- No overflow policy beyond returning the unqueued value to the producer.
- The crate does not guarantee hard real-time deadlines for any target.
