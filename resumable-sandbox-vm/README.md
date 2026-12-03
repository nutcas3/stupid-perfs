# Resumable Sandbox VM

An experimental, bounded integer bytecode interpreter with caller-owned
execution state and resumable snapshots. The core is `no_std` and has no
third-party dependencies.

The crate does not yet integrate with a database trigger, browser rendering
engine, or another host sandbox.

## Features

- Fixed stack capacity selected at compile time with a const generic.
- Borrowed bytecode and no heap allocation in the interpreter.
- Caller-controlled instruction budget for each `run` call.
- Per-instruction rollback of the program counter and visible stack on traps.
- Versioned (`RVM2`) snapshots with program fingerprint and CRC-32 corruption
  detection.
- Restore-time validation of snapshot size, stack depth, program counter
  boundaries, and halted state.

## Quick Start

Add the crate as a path dependency:

```toml
[dependencies]
resumable-sandbox-vm = { path = "../resumable-sandbox-vm" }
```

The bytecode below pushes 40 and 2, adds them, then halts:

```rust
use resumable_sandbox_vm::{Machine, RunStatus};

fn main() -> Result<(), resumable_sandbox_vm::Error> {
    let program = [
        0x01, 40, 0, 0, 0, // PUSH_I32 40
        0x01, 2, 0, 0, 0,  // PUSH_I32 2
        0x02,              // ADD
        0x00,              // HALT
    ];

    let mut vm = Machine::<8>::new(&program)?;
    assert_eq!(vm.run(2)?, RunStatus::Yielded);

    let mut snapshot = [0_u8; 128];
    let snapshot_len = vm.serialize(&mut snapshot)?;
    let mut vm = Machine::<8>::restore(&program, &snapshot[..snapshot_len])?;

    assert_eq!(vm.run(2)?, RunStatus::Halted);
    assert_eq!(vm.stack(), &[42]);
    Ok(())
}
```

`run(budget)` executes at most that many bytecode instructions. A `Yielded`
result means the budget was exhausted before `HALT`; `Halted` means the machine
executed the halt instruction. Errors are returned as `Result`, not panics.

## Bytecode

Each instruction is one opcode byte, except `PUSH_I32`, which is followed by a
four-byte little-endian signed integer.

| Opcode | Instruction | Stack effect |
| ---: | --- | --- |
| `0x00` | `HALT` | Stops execution |
| `0x01` | `PUSH_I32 value` | Pushes one `i32` |
| `0x02` | `ADD` | Replaces two values with their checked sum |
| `0x03` | `SUB` | Replaces two values with their checked difference |
| `0x04` | `MUL` | Replaces two values with their checked product |
| `0x05` | `DUP` | Duplicates the top value |
| `0x06` | `DROP` | Removes the top value |

Stack underflow, stack overflow, malformed/truncated instructions, unknown
opcodes, and checked-arithmetic overflow are reported as errors.
If an instruction errors, the VM restores its PC and stack length to their
values at the start of that instruction; retrying without changing the
program or machine configuration will encounter the same trap again.

## Snapshot Format and Trust

Snapshots include a version marker, a 32-bit program fingerprint, program
counter, stack depth, halted flag, stack values, and a CRC-32 checksum.
`restore` rejects malformed sizes, invalid flags, incompatible programs,
non-instruction-boundary PCs, and checksum mismatches.

The checksum detects accidental corruption; it is **not** a cryptographic MAC.
Snapshots must come from trusted storage. Do not accept snapshots from an
untrusted party without adding caller-side authentication.

## Resource Model

`Machine<'program, STACK>` contains an inline `[i32; STACK]` stack and borrows
the program slice. The caller chooses the stack capacity and controls the size
of each snapshot buffer. The interpreter has no dynamic stack growth, host
calls, branches, loops, floating-point values, or recursion.

The instruction budget bounds interpreter steps, not wall-clock time. No
specific sandbox's recursion limit, instruction accounting, or persistence
behavior has been measured.

## Build and Test

Run from this directory:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests cover bounded execution/resume equivalence, state corruption and
program mismatch, invalid opcodes, stack errors, arithmetic errors, and
instruction rollback.

## Current Limits

- No branches, loops, calls, host functions, or full Forth/Lisp language.
- No host sandbox adapter or wall-clock fuel accounting.
- No snapshot encryption or authentication.
- No persistent storage implementation; snapshots are byte slices supplied by
  the caller.
