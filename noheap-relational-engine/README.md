# No-Heap Relational Engine

An experimental, allocation-free Rust storage core built around caller-owned
memory. The crate provides a slotted key/value page, a bounded arena-backed
B-tree index, and an append-only database facade that connects indexed `u32`
keys to stable row identifiers.

This is a systems-programming MVP, not a SQL database.

## Features

- `#![no_std]`; the library has no dependencies and does not use a heap
  allocator.
- Caller supplies all writable storage as a mutable byte slice.
- Slotted pages store borrowed key/value byte strings and support linear
  lookups and predicate scans.
- `BTreeIndex` maps `u32` keys to `u32` values using fixed-size nodes in a
  caller-provided arena.
- `Database` stores `u32` keys in the page and uses the B-tree to find stable,
  slot-based row identifiers.
- Arena exhaustion, duplicate keys, malformed pages, and malformed indexes
  are reported as errors.

## Quick Start

Add the crate as a path dependency:

```toml
[dependencies]
noheap-relational-engine = { path = "../noheap-relational-engine" }
```

Create a database over a fixed 16 KiB buffer:

```rust
use noheap_relational_engine::{Database, Error};

fn main() -> Result<(), Error> {
    let mut arena = [0_u8; 16 * 1024];
    let mut database = Database::format(&mut arena)?;

    let row_id = database.insert(42, b"temperature=21")?;
    assert_eq!(row_id, 0);
    assert_eq!(database.get(42)?, Some(&b"temperature=21"[..]));
    assert_eq!(database.get(7)?, None);

    Ok(())
}
```

`Database::format` divides the arena evenly between page storage and the index.
Use `Database::format_with_index_bytes` when the workload needs a custom split;
reopen it with `Database::open_with_index_bytes` and the same index-region size.

The lower-level components are also available independently:

```rust
use noheap_relational_engine::{BTreeIndex, Page};

fn main() -> Result<(), noheap_relational_engine::Error> {
    let mut page_memory = [0_u8; 8 * 1024];
    let mut index_memory = [0_u8; 8 * 1024];
    let mut page = Page::format(&mut page_memory)?;
    let mut index = BTreeIndex::format(&mut index_memory)?;

    page.insert(b"sensor-name", b"north")?;
    index.insert(7, 0)?; // key 7 maps to the caller-chosen row ID 0
    Ok(())
}
```

## Components

### `Page`

`Page::format` initializes a fixed-size slotted page; `Page::open` validates
and reopens one. `insert` stores unique byte-slice keys and values.
`insert_with_row_id` also returns the row's append-only slot number.
`get` returns a borrowed value, `get_row` returns borrowed key/value slices by
row ID, and `scan_where` visits matching rows without building a result
collection.

The page is append-only: it does not implement deletion, compaction, or update.
Row IDs remain stable because slots are not removed or reordered.

### `BTreeIndex`

`BTreeIndex::format` initializes an index region; `open` validates its node
structure, ordering, child references, and leaf depth. `insert` rejects
duplicate keys and preflights the node capacity required for splits.
`get` returns the mapped `u32` value. `entry_count` and `node_count` report
bounded index usage.

The index owns no storage outside the supplied slice. Its fixed node format
uses 34 bytes per node plus a 6-byte header. It does not implement deletion.

### `Database`

`Database` integrates the page and index for append-only `u32` keys.
`insert` checks space in both regions before writing, returns a stable row ID,
and reports `Error::IndexFull` without appending the page row when the index
cannot accept the key. `open` validates the page/index relationship.
`get` uses the index and verifies the stored row key.

`remove` currently returns `Error::DeletionUnsupported`; this is explicit
rather than silently leaving stale index entries.

## Errors

The public `Error` enum includes:

- `ArenaTooSmall` / `ArenaTooLarge`: the supplied slice cannot be represented
  by the page or index format.
- `Full`: the page has no room for the new record.
- `IndexFull`: the B-tree has no room for the required node split.
- `DuplicateKey`: an insert would duplicate a page or index key.
- `Corrupt`: a page, index, or cross-reference failed validation.
- `DeletionUnsupported`: the append-only database does not remove rows.

## Memory and Safety Model

The database uses only its caller-provided arena for persistent mutable data.
Temporary values such as a B-tree node are fixed-size stack locals. The crate
does not provide crash consistency, journaling, transactions across power
failure, concurrent access, or an allocator-denial harness.

The default 16 KiB example is an in-memory configuration, not a promise that
every workload fits. Page and index capacity depend on record sizes, key
distribution, and tree splits.

## Build and Test

Run these commands from this directory:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

Tests cover page insertion/lookups/scans, corruption checks, arena exhaustion,
B-tree splits and reopen, database/index consistency, and the 16 KiB layout.

## Current Limits

- No SQL parser, query planner, joins, or general relational schema.
- No row deletion, page compaction, or B-tree deletion.
- The database facade indexes only `u32` keys; the lower-level page accepts
  arbitrary byte-slice keys.
- In-memory storage only; no durability or multi-operation transaction log.
- No concurrent readers or writers.

The `PLAN.md` file records the broader project roadmap; this README describes
the functionality currently implemented.
