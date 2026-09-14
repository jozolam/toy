# Repository Agent Instructions

## Repository hygiene

- Do not commit local notes, temporary profiling output, or generated benchmark
  data.
- Keep IDE metadata and `target/` unversioned.

## README maintenance

- Treat `README.md` as the source of truth for current behavior, architecture,
  commands, design decisions, performance characteristics, and limitations.
- Update affected documentation whenever code, dependencies, interfaces,
  behavior, tests, or measured design decisions change.
- Document only current behavior.

## Architecture

- The CLI uses the fixed two-worker parallel path by default.
- Keep the sequential implementation available, correct, tested, and documented
  as the reference path.
- Preserve strict per-client transaction order in every processing path.
- Reject duplicate deposit/withdrawal transaction IDs globally before sharding;
  retain the duplicate event without applying its financial effect.
- `PaymentEngine` is the only allowed kind of long-lived mutable application
  state. A parallel worker may exclusively own one shard.
- Do not share engine shards through `Arc<Mutex<_>>`.
- Do not add runtime globals, singletons, thread-local state, lazy caches, or
  initialize-once containers.
- Do not add `unsafe` code.

## Rust style

- Follow the configured Rust and Clippy lints.
- Prefer ownership and borrowing over cloning, exhaustive matches, explicit
  domain types, checked arithmetic, and errors that preserve useful context.
- Remove dead code instead of suppressing warnings.
- Keep direct dependencies within the established project constraints.

## Validation

- Add a focused regression test for every discovered edge case.
- Cover externally observable CLI success and failure behavior, including the
  guarantee that failures produce no partial account output.
- Keep sequential, parallel, and independent-reference behavior equivalent.
- For every functional code, test, dependency, or configuration change, run:

  ```bash
  cargo fmt --all -- --check
  cargo clippy --all-targets --all-features
  cargo test --all-features
  ```

- Run relevant existing benchmarks for performance changes.
