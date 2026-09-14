# Simple Toy Payment Engine

A Rust command-line application that reads transactions from CSV, applies them
to client accounts, and writes final balances as CSV.

## Build and run

The crate uses Rust 2024 edition and requires Rust 1.85 or newer.

```bash
cargo build
cargo run -- transactions.csv > accounts.csv
```

The input path is the first and only argument. Account CSV is written to
standard output; diagnostics are written to standard error.

### External smoke test

The repository includes `example_transactions.csv`, which exercises deposits,
withdrawals, dispute resolution, chargeback locking, and an insufficient
withdrawal.

From the repository root:

```bash
cargo run --release -- example_transactions.csv > accounts.csv
cat accounts.csv
```

Expected output:

```csv
client,available,held,total,locked
1,7.75,0.0,7.75,false
2,0.0,0.0,0.0,true
3,1.0,0.0,1.0,false
```

## Input

The expected header is:

```csv
type,client,tx,amount
```

Example:

```csv
type,client,tx,amount
deposit,1,1,1.0
deposit,2,2,2.0
deposit,1,3,2.0
withdrawal,1,4,1.5
withdrawal,2,5,3.0
```

| Column | Validation |
| --- | --- |
| `type` | `deposit`, `withdrawal`, `dispute`, `resolve`, or `chargeback` |
| `client` | Unsigned 16-bit integer |
| `tx` | Unsigned 32-bit integer; repeated deposit/withdrawal IDs are rejected globally |
| `amount` | Non-negative decimal with at most four fractional digits for deposits and withdrawals |

Dispute, resolve, and chargeback records do not carry an amount. They may use
three fields, an empty fourth field, or a decimal zero:

```csv
dispute,1,1
resolve,1,1,
chargeback,1,1,0.0000
```

The parser accepts surrounding whitespace, quoted fields, UTF-8 BOM input,
CRLF, blank or whitespace-only physical lines, and a final row without a
newline. Headers are exact and ordered. Malformed rows, invalid values,
non-zero lifecycle amounts, and amounts with more than four fractional digits
fail the complete input.

## Transaction behavior

Each client has one asset account.

| Transaction | Effect |
| --- | --- |
| Deposit | Increases available and total funds |
| Withdrawal | Decreases available and total funds when available funds are sufficient |
| Dispute | Moves an accepted deposit amount from available to held |
| Resolve | Moves an actively disputed amount from held back to available |
| Chargeback | Removes an actively disputed amount from held and total, then locks the account |

An insufficient withdrawal is rejected without changing any balance. A
missing, cross-client, withdrawal, or otherwise ineligible dispute reference is
also rejected without changing balances.

The first syntactically valid deposit or withdrawal reserves its transaction ID
globally, even when that financial event is rejected for insufficient funds or
a locked account. Any later deposit or withdrawal with the same ID is retained
as `Rejected(DuplicateTransactionId)` and cannot apply funds again. Lifecycle
rows intentionally reuse the original transaction ID as a reference and are
not considered duplicate financial transactions.

If a client is referenced only by a duplicate financial row, its rejected
history is retained internally but no zero-balance account row is emitted.
Account output begins with that client's first non-duplicate financial
reference.

Every syntactically valid event is retained in the client's chronological
history with an accepted or rejected status. Once a chargeback locks an
account, all later events for that client are retained as rejected and do not
change the account.

A disputed deposit may already have been spent, so a dispute can make
`available` negative. Charging back those spent funds can also make `total`
negative; the resulting account is locked.

## Output

Output columns are:

```csv
client,available,held,total,locked
```

For the example input:

```csv
client,available,held,total,locked
1,1.5,0.0,1.5,false
2,2.0,0.0,2.0,false
```

Rows are sorted by client ID. Amounts omit unnecessary trailing zeroes but
always retain at least one decimal place. `total` is derived as
`available + held`.

## Design

### Fixed-point amounts

`Amount` stores an `i128` scaled by 10,000. This avoids binary floating-point
rounding while preserving four-decimal precision. All balance arithmetic is
checked before state is mutated, so overflow cannot leave an account partially
updated.

### Streaming validation

The input layer uses a 64 KiB `csv::Reader` buffer and reuses one `ByteRecord`.
Records are parsed only when requested; the complete input is never collected
before processing. Field positions are known after exact header validation, so
values are parsed directly without a second record-dispatch layer.

#### Why there is no direct Serde dependency

Serde-based record deserialization was evaluated, but the schema is fixed and
the header names and positions are validated before any data row is processed.
The parser also has type-dependent rules: financial rows require four fields
and an amount, while lifecycle rows may contain three fields and no amount.
Direct `ByteRecord` parsing expresses those rules and attaches precise
record/line/byte diagnostics without an additional mapping layer.

Reusing one `ByteRecord` also avoids allocating or cloning a record for every
row. In project benchmarks, replacing Serde dispatch with direct reusable-record
parsing improved parsing and end-to-end processing by roughly 17-21%. The `csv`
crate therefore remains the only direct dependency.

If any input or processing error occurs, account output remains empty. Final
output is written only after the complete stream has succeeded.

### Embedding in a server

The processing APIs are generic over `std::io::Read`, so they are not limited to
regular files. A buffered TCP stream, FIFO, in-memory buffer, or another
blocking reader can be passed directly to the parser. Input bytes and CSV
records are consumed incrementally; the parser keeps only its 64 KiB buffer and
one reusable record.

This does not make the complete application constant-memory. Account state is
retained until final output, and this project deliberately keeps every valid
transaction in chronological history. Memory therefore grows with the number
of clients and valid rows even though the raw CSV is never loaded upfront.
Final account output is also delayed until the stream succeeds so invalid input
cannot produce partial results.

For thousands of concurrent network streams, creating two dedicated OS threads
for every connection would not scale. A server should instead:

- use `process_csv_sequential` for each independent stream on a bounded worker
  pool, or route decoded transactions through a shared bounded executor;
- apply connection limits, backpressure, read deadlines, and input-size limits;
- keep one exclusively owned `PaymentEngine` per independent ledger instead of
  sharing engines through a global mutex;
- persist or externalize transaction history when unbounded in-memory retention
  is unsuitable;
- keep the domain engine synchronous and put asynchronous behavior only at the
  network boundary when using an async runtime.

The current APIs assume each input stream is already chronological. If
transactions for the same ledger or client can arrive through multiple TCP
connections, the server must establish one deterministic order before applying
or sharding them. Parallel processing may reorder different clients relative to
each other, but it must never reorder events for the same client.

### Account state and history

`PaymentEngine` stores clients in a `HashMap<u16, ClientState>`. Each client
state contains:

- an optional account;
- chronological `Vec<Transaction>` history;
- an eager `BTreeMap<u32, usize>` from accepted deposit IDs to stable history
  positions.

The B-tree keeps unordered transaction IDs at logarithmic worst-case lookup and
insertion. It stores only a history position; the amount and dispute state
remain in the retained transaction.

Standalone `PaymentEngine` use maintains a randomly seeded global
`HashSet<u32>` of financial transaction IDs. The parallel dispatcher maintains
the equivalent set before client sharding, so duplicates are detected even when
the repeated ID belongs to another client and would otherwise reach a different
worker.

### Parallel processing

The CLI uses `process_csv`, a fixed two-worker one-shot parallel path.
`process_csv_sequential` remains available as the reference implementation, and
`process_csv_with_workers` accepts an explicit worker count from 1 through 256.

Parallel processing preserves correctness by routing every client to one stable
worker:

```text
streaming parser
  -> global deposit/withdrawal ID check
  -> worker = client_id % worker_count
  -> batches of up to 128 transactions
  -> bounded FIFO channel per worker
  -> exclusively owned PaymentEngine shard
  -> globally sorted account output
```

All events for one client therefore remain ordered, while different clients can
be processed concurrently. Each worker owns its engine shard; no shared engine
mutex is used.

Workers report their first engine failure through a side channel. The
dispatcher checks for failures at batch boundaries, stops reading large inputs
early, joins every worker, and deterministically reports the earliest input or
engine error.

## Error handling and safety

Public processing functions return `ProcessError`, which distinguishes input,
engine, worker, worker-count, and output failures while preserving underlying
error sources.

The crate:

- forbids `unsafe` code;
- uses no global mutable state;
- does not share engine state through `Arc<Mutex<_>>`;
- validates worker counts before allocation or thread creation;
- rejects globally duplicated financial transaction IDs before applying funds;
- bounds and escapes invalid-header diagnostics;
- rejects replay of an already processed transaction;
- treats diagnostic writes to standard error as best effort.

## Performance

Representative release results on the development machine:

| Workload | Typical result |
| --- | ---: |
| 250,000-row sequential end to end | 64-79 ms |
| 250,000-row two-worker end to end | 49-56 ms |
| Parse 500,000 rows | 54-66 ms |
| Process 300,000 dispute lifecycle events | 52-58 ms |
| Format 50,000 accounts | 12-20 ms |

Absolute timings depend on CPU frequency, temperature, affinity, and host load.
The two-worker path is the measured default for the target workload. On a
single CPU, callers may prefer `process_csv_sequential`.

Global duplicate detection adds one randomly seeded `HashSet<u32>` insertion
for each deposit or withdrawal on the serial input path. In back-to-back
comparisons with the previous permissive implementation, 250,000-row workloads
were roughly 20-50% slower and 2,000,000-row workloads were roughly 50-85%
slower as the distinct-ID set outgrew CPU caches. One million unique financial
IDs added about 15 MiB peak memory. This is an intentional correctness and
idempotency cost: the cheaper non-randomized hasher experiment recovered only a
small portion while weakening collision resistance for untrusted IDs.

Relevant optimizations include:

- `[profile.dev] opt-level = 2` for practical `cargo run` performance;
- fat LTO and one codegen unit for release builds;
- reusable CSV records and direct field parsing;
- compact 32-byte retained transactions;
- history-position dispute indexes;
- global financial transaction idempotency checks;
- allocation-free amount formatting;
- compact, unpadded CSV output;
- batched bounded worker channels.

### Coverage

Coverage was measured with `cargo-llvm-cov` 0.9.0 across the complete unit,
CLI, and differential suite. Test and benchmark source files were excluded from
the production summary:

| Metric | Coverage |
| --- | ---: |
| Lines | 99.16% |
| Functions | 98.99% |
| Regions | 98.04% |

The remaining uncovered source paths are operating-system thread-spawn cleanup,
a metadata-inspection race after a file has opened, and the
scheduler-dependent early worker-failure polling branch. Exercising those paths
deterministically would require platform hooks or timing assumptions rather
than a meaningful behavioral assertion.

Generate equivalent reports with:

```bash
cargo llvm-cov clean --workspace
cargo llvm-cov --all-features --no-report
mkdir -p target/coverage
cargo llvm-cov report --ignore-filename-regex '(^|/)(tests|benches)/' \
  | tee target/coverage/summary.txt
cargo llvm-cov report --show-missing-lines \
  --ignore-filename-regex '(^|/)(tests|benches)/' \
  > target/coverage/missing-lines.txt
cargo llvm-cov report --lcov --output-path target/coverage/lcov.info \
  --ignore-filename-regex '(^|/)(tests|benches)/'
cargo llvm-cov report --html \
  --output-dir target/coverage/html \
  --ignore-filename-regex '(^|/)(tests|benches)/'
```

The latest local artifacts are ignored by Git and stored at:

- `target/coverage/summary.txt`
- `target/coverage/missing-lines.txt`
- `target/coverage/lcov.info`
- `target/coverage/html/html/index.html`

### Samply profile baseline

The available symbolicated CPU profile used Samply 0.13.1 and was captured
before global duplicate-ID enforcement. It is retained as the parser/worker
baseline. The capture was restricted to three CPUs to cover the parser plus
two-worker topology and contained 2,000,000 transactions:

```text
sequential: 428.329 ms average, 4,669,312 transactions/second
parallel (2 workers): 325.668 ms average, 6,141,229 transactions/second
parallel speedup: 1.32x
```

Main-thread exclusive samples were concentrated in CSV parsing and validation:

| Function | Exclusive samples |
| --- | ---: |
| `csv_core::reader::Reader::read_record` | 17.4% |
| `TransactionStream::next` | 13.1% |
| input field extraction | 12.3% |
| `PaymentEngine::process` | 9.5% |
| transaction history retention | 8.5% |
| UTF-8 validation | 7.1% |
| whitespace trimming | 5.9% |
| amount parsing | 4.9% |

Across worker threads, `PaymentEngine::process` accounted for 63.8% inclusive
samples and history retention for 39.4%. Channel receive/wait activity was
31.9%, while dispatcher batch sending did not appear among the dominant
functions. This confirmed that parsing was the main serial cost and workers
primarily spent CPU on engine state and retained history rather than channel
handoff in the pre-idempotency implementation.

Global duplicate protection changes the final hot path by adding one randomly
seeded `HashSet<u32>` insertion for every deposit or withdrawal on the serial
input thread. A later duplicate-aware 2,000,000-row benchmark measured:

```text
sequential: 816.953 ms average, 2,448,122 transactions/second
parallel (2 workers): 612.762 ms average, 3,263,910 transactions/second
parallel speedup: 1.33x
```

The global ID registry is therefore a deliberate new serial and memory cost.
These later timings describe current throughput but are not a direct comparison
with the older profile run because build and host conditions differed.
The pre-idempotency sample percentages should not be interpreted as a complete
attribution of the current implementation.

The symbolicated profile and its required sidecar are ignored by Git and stored
at:

- `target/profiling/e2e-pre-idempotency.json.gz`
- `target/profiling/e2e-pre-idempotency.json.syms.json`

Open the retained baseline profile with:

```bash
samply load target/profiling/e2e-pre-idempotency.json.gz
```

To capture and open a replacement profile for the current implementation:

```bash
CARGO_PROFILE_BENCH_DEBUG=1 cargo bench --bench e2e --no-run
mkdir -p target/profiling
taskset -c 0-2 env \
  PAYMENT_BENCH_TRANSACTIONS=2000000 \
  PAYMENT_BENCH_WORKERS=2 \
  samply record --save-only --reuse-threads --unstable-presymbolicate \
  --output target/profiling/e2e-duplicate-aware.json.gz \
  target/release/deps/e2e-<hash>
samply load target/profiling/e2e-duplicate-aware.json.gz
```

Full history retention and the global financial ID set make memory usage
O(number of valid input rows plus unique deposit/withdrawal IDs). A release run
with one million unique financial IDs used about 74 MiB peak RSS. Extremely
large records are not application-capped before the CSV reader allocates them.

## Tests

Run the required checks:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features
cargo test --all-features
```

The suite contains:

- 70 library unit tests;
- 24 end-to-end CLI tests;
- 5 deterministic differential tests comparing sequential, parallel, and an
  independent reference model.

Run benchmarks with:

```bash
cargo bench --bench e2e
cargo bench --bench parsing
cargo bench --bench transaction_index
cargo bench --bench output
```

The end-to-end benchmark supports `PAYMENT_BENCH_TRANSACTIONS` and
`PAYMENT_BENCH_WORKERS`.

## Dependencies

The only direct third-party dependency is `csv`. The implementation uses the
Rust standard library for all other functionality.

## Project layout

| Path | Responsibility |
| --- | --- |
| `src/main.rs` | CLI arguments, file handling, stdout/stderr |
| `src/input.rs` | Streaming CSV parsing and validation |
| `src/amount.rs` | Fixed-point decimal parsing and formatting |
| `src/engine.rs` | Account processing, dispute state, transaction history |
| `src/app.rs` | Sequential and parallel stream orchestration |
| `src/output.rs` | Deterministic account CSV output |
| `example_transactions.csv` | External smoke-test transaction input |
| `tests/cli.rs` | End-to-end command tests |
| `tests/differential.rs` | Sequential/parallel/reference-model equivalence |
