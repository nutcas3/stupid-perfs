# Constrained Rust Systems Projects

This directory contains four **independent** Rust library projects exploring
fixed memory, `no_std`, explicit state, and bounded execution. It is not a
Cargo workspace; each crate has its own manifest and test commands.

## Projects

- [No-Heap Relational Engine](noheap-relational-engine/README.md) — caller-owned
  slotted pages, an arena-backed B-tree, and an append-only indexed database.
- [Type-State Binary Protocol](typestate-protocol/README.md) — bounded binary
  RPC frames and compile-time local connection lifecycle states.
- [Real-Time Micro-DSP](realtime-micro-dsp/README.md) — fixed-capacity SPSC
  queue and fixed-point Q1.15 multiplication.
- [Resumable Sandbox VM](resumable-sandbox-vm/README.md) — bounded bytecode
  execution and versioned resumable state.

Each README documents its APIs, build/test commands, constraints, and current
limitations. These are experimental MVPs rather than production-ready
databases, protocol stacks, DSP engines, or sandbox runtimes.

## Testing

Run each crate's tests from the repository root:

```sh
cargo test --manifest-path noheap-relational-engine/Cargo.toml
cargo test --manifest-path typestate-protocol/Cargo.toml
cargo test --manifest-path realtime-micro-dsp/Cargo.toml
cargo test --manifest-path resumable-sandbox-vm/Cargo.toml
```
