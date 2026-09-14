use crate::{
    EngineError, FinancialIdStatus, InputError, PaymentEngine, Transaction, TransactionStream,
    read_transactions, write_accounts,
};
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::io::{self, Read, Write};
use std::mem;
use std::num::NonZeroUsize;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread::{self, JoinHandle};

const WORK_BATCH_SIZE: usize = 128;
const WORK_QUEUE_CAPACITY: usize = 8;
const DEFAULT_WORKER_COUNT: usize = 2;
const MAX_WORKER_COUNT: usize = 256;

/// Sorts after every real input position, so a worker lifecycle failure is only
/// reported when nothing earlier failed.
const LIFECYCLE_FAILURE_SEQUENCE: usize = usize::MAX;

struct WorkItem {
    sequence: usize,
    transaction: Transaction,
    financial_id_status: FinancialIdStatus,
}

#[derive(Clone, Copy)]
struct WorkerFailure {
    sequence: usize,
    error: EngineError,
}

struct WorkerOutcome {
    engine: PaymentEngine,
    failure: Option<WorkerFailure>,
}

struct SequencedFailure {
    sequence: usize,
    error: ProcessError,
}

/// Error returned while processing a complete transaction CSV stream.
#[derive(Debug)]
#[non_exhaustive]
pub enum ProcessError {
    Input(InputError),
    Engine(EngineError),
    InvalidWorkerCount { requested: usize, maximum: usize },
    Worker(io::Error),
    Output(csv::Error),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(error) => write!(formatter, "input processing failed: {error}"),
            Self::Engine(error) => write!(formatter, "engine processing failed: {error}"),
            Self::InvalidWorkerCount { requested, maximum } => write!(
                formatter,
                "worker count must be between 1 and {maximum}, found {requested}"
            ),
            Self::Worker(error) => write!(formatter, "parallel worker failed: {error}"),
            Self::Output(error) => write!(formatter, "output failed: {error}"),
        }
    }
}

impl Error for ProcessError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Input(error) => Some(error),
            Self::Engine(error) => Some(error),
            Self::InvalidWorkerCount { .. } => None,
            Self::Worker(error) => Some(error),
            Self::Output(error) => Some(error),
        }
    }
}

impl From<InputError> for ProcessError {
    fn from(error: InputError) -> Self {
        Self::Input(error)
    }
}

impl From<EngineError> for ProcessError {
    fn from(error: EngineError) -> Self {
        Self::Engine(error)
    }
}

impl From<csv::Error> for ProcessError {
    fn from(error: csv::Error) -> Self {
        Self::Output(error)
    }
}

struct Workers {
    senders: Vec<SyncSender<Vec<WorkItem>>>,
    handles: Vec<JoinHandle<WorkerOutcome>>,
    failures: Receiver<WorkerFailure>,
    worker_count: NonZeroUsize,
}

/// Processes one CSV stream with the default two-worker parallel pipeline.
///
/// # Errors
///
/// Returns an input, engine, worker lifecycle, thread creation, or output error.
pub fn process_csv<R, W>(reader: R, writer: &mut W) -> Result<(), ProcessError>
where
    R: Read,
    W: Write,
{
    process_csv_with_workers(reader, writer, DEFAULT_WORKER_COUNT)
}

/// Processes one CSV stream with stable client sharding.
///
/// # Errors
///
/// Returns an error when the worker pool cannot be created or processing fails.
pub fn process_csv_with_workers<R, W>(
    reader: R,
    writer: &mut W,
    worker_count: usize,
) -> Result<(), ProcessError>
where
    R: Read,
    W: Write,
{
    let requested_worker_count = worker_count;
    let Some(worker_count) = NonZeroUsize::new(worker_count) else {
        return Err(ProcessError::InvalidWorkerCount {
            requested: requested_worker_count,
            maximum: MAX_WORKER_COUNT,
        });
    };
    if worker_count.get() > MAX_WORKER_COUNT {
        return Err(ProcessError::InvalidWorkerCount {
            requested: requested_worker_count,
            maximum: MAX_WORKER_COUNT,
        });
    }
    let transactions = read_transactions(reader)?;
    let workers = spawn_workers(worker_count)?;
    process_parallel(transactions, writer, workers)
}

/// Processes CSV synchronously on the calling thread.
///
/// This is the correctness reference for the parallel CLI path.
///
/// # Errors
///
/// Returns an input, engine, or output error from the first failed operation.
pub fn process_csv_sequential<R, W>(reader: R, writer: &mut W) -> Result<(), ProcessError>
where
    R: Read,
    W: Write,
{
    let transactions = read_transactions(reader)?;
    let mut engine = PaymentEngine::new();

    for transaction in transactions {
        engine.process(transaction?)?;
    }

    write_accounts(writer, engine.accounts())?;
    Ok(())
}

fn spawn_workers(worker_count: NonZeroUsize) -> Result<Workers, ProcessError> {
    let (failure_sender, failures) = mpsc::channel();
    let mut senders = Vec::with_capacity(worker_count.get());
    let mut handles: Vec<JoinHandle<WorkerOutcome>> = Vec::with_capacity(worker_count.get());

    for worker_index in 0..worker_count.get() {
        let (sender, receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        let failure_sender = failure_sender.clone();
        match thread::Builder::new()
            .name(format!("payment-worker-{worker_index}"))
            .spawn(move || run_worker(receiver, &failure_sender))
        {
            Ok(handle) => {
                senders.push(sender);
                handles.push(handle);
            }
            Err(error) => {
                drop(senders);
                for handle in handles {
                    let _ = handle.join();
                }
                return Err(ProcessError::Worker(error));
            }
        }
    }
    drop(failure_sender);

    Ok(Workers {
        senders,
        handles,
        failures,
        worker_count,
    })
}

fn process_parallel<R, W>(
    transactions: TransactionStream<R>,
    writer: &mut W,
    workers: Workers,
) -> Result<(), ProcessError>
where
    R: Read,
    W: Write,
{
    let Workers {
        senders,
        handles,
        failures,
        worker_count,
    } = workers;
    let mut failure = dispatch_transactions(transactions, &senders, worker_count, &failures);
    drop(senders);
    let mut engines = Vec::with_capacity(handles.len());
    let mut worker_stopped = false;

    for handle in handles {
        match handle.join() {
            Ok(outcome) => {
                if let Some(worker_failure) = outcome.failure {
                    record_earliest_failure(
                        &mut failure,
                        SequencedFailure {
                            sequence: worker_failure.sequence,
                            error: worker_failure.error.into(),
                        },
                    );
                }
                engines.push(outcome.engine);
            }
            Err(_) => worker_stopped = true,
        }
    }
    if worker_stopped {
        record_earliest_failure(
            &mut failure,
            SequencedFailure {
                sequence: LIFECYCLE_FAILURE_SEQUENCE,
                error: ProcessError::Worker(io::Error::other(
                    "a payment worker stopped unexpectedly",
                )),
            },
        );
    }

    if let Some(failure) = failure {
        return Err(failure.error);
    }

    write_accounts(writer, engines.iter().flat_map(PaymentEngine::accounts))?;
    Ok(())
}

fn run_worker(
    receiver: Receiver<Vec<WorkItem>>,
    failure_sender: &Sender<WorkerFailure>,
) -> WorkerOutcome {
    let mut engine = PaymentEngine::new();
    let mut failure = None;

    for items in receiver {
        for item in items {
            if failure.is_none() {
                if let Err(error) =
                    engine.process_globally_validated(item.transaction, item.financial_id_status)
                {
                    let worker_failure = WorkerFailure {
                        sequence: item.sequence,
                        error,
                    };
                    let _ = failure_sender.send(worker_failure);
                    failure = Some(worker_failure);
                }
            }
        }
    }

    WorkerOutcome { engine, failure }
}

fn dispatch_transactions<R: Read>(
    transactions: TransactionStream<R>,
    senders: &[SyncSender<Vec<WorkItem>>],
    worker_count: NonZeroUsize,
    worker_failures: &Receiver<WorkerFailure>,
) -> Option<SequencedFailure> {
    let mut batches: Vec<Vec<WorkItem>> = (0..senders.len())
        .map(|_| Vec::with_capacity(WORK_BATCH_SIZE))
        .collect();
    let mut failure = None;
    let mut financial_transaction_ids = HashSet::new();
    // Also marks the point at which a later dispatch failure was observed.
    let mut next_sequence = 0;

    for transaction in transactions {
        if next_sequence % WORK_BATCH_SIZE == 0
            && record_worker_failures(worker_failures, &mut failure)
        {
            break;
        }
        let sequence = next_sequence;
        let transaction = match transaction {
            Ok(transaction) => transaction,
            Err(error) => {
                failure = Some(SequencedFailure {
                    sequence,
                    error: error.into(),
                });
                break;
            }
        };
        let financial_id_status =
            FinancialIdStatus::classify(&transaction, &mut financial_transaction_ids);
        let worker_index = worker_index(transaction.client(), worker_count);
        let batch = &mut batches[worker_index];
        batch.push(WorkItem {
            sequence,
            transaction,
            financial_id_status,
        });

        if batch.len() == WORK_BATCH_SIZE {
            if let Some(send_failure) =
                send_batch(&senders[worker_index], worker_index, batch, sequence)
            {
                failure = Some(send_failure);
                break;
            }
            if record_worker_failures(worker_failures, &mut failure) {
                break;
            }
        }
        next_sequence += 1;
    }

    for (worker_index, batch) in batches.iter_mut().enumerate() {
        if let Some(send_failure) =
            send_batch(&senders[worker_index], worker_index, batch, next_sequence)
        {
            record_earliest_failure(&mut failure, send_failure);
        }
    }
    record_worker_failures(worker_failures, &mut failure);

    failure
}

fn send_batch(
    sender: &SyncSender<Vec<WorkItem>>,
    worker_index: usize,
    batch: &mut Vec<WorkItem>,
    failure_sequence: usize,
) -> Option<SequencedFailure> {
    if batch.is_empty() {
        return None;
    }
    let items = mem::replace(batch, Vec::with_capacity(WORK_BATCH_SIZE));

    if sender.send(items).is_err() {
        Some(SequencedFailure {
            sequence: failure_sequence,
            error: ProcessError::Worker(io::Error::other(format!(
                "payment worker {worker_index} stopped accepting transactions"
            ))),
        })
    } else {
        None
    }
}

fn record_worker_failures(
    receiver: &Receiver<WorkerFailure>,
    current: &mut Option<SequencedFailure>,
) -> bool {
    let mut found_failure = false;
    for failure in receiver.try_iter() {
        found_failure = true;
        record_earliest_failure(
            current,
            SequencedFailure {
                sequence: failure.sequence,
                error: failure.error.into(),
            },
        );
    }
    found_failure
}

fn record_earliest_failure(current: &mut Option<SequencedFailure>, candidate: SequencedFailure) {
    *current = Some(earliest_failure(current.take(), candidate));
}

/// Keeps whichever failure describes the earliest input position, so a worker
/// that stops later never masks the first real input or engine failure.
fn earliest_failure(
    current: Option<SequencedFailure>,
    candidate: SequencedFailure,
) -> SequencedFailure {
    match current {
        Some(failure) if failure.sequence <= candidate.sequence => failure,
        _ => candidate,
    }
}

fn worker_index(client: u16, worker_count: NonZeroUsize) -> usize {
    usize::from(client) % worker_count.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;
    use std::io::Cursor;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OutputFailingWriter(Vec<u8>);
    struct CountingReader {
        input: Cursor<Vec<u8>>,
        bytes_read: Arc<AtomicUsize>,
    }

    impl Write for OutputFailingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("output failed"))
        }
    }

    impl Read for CountingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.input.read(buffer)?;
            self.bytes_read.fetch_add(read, Ordering::Relaxed);
            Ok(read)
        }
    }

    const INPUT: &str = "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,2,4.0
withdrawal,1,3,2.0
dispute,1,1,
resolve,1,1,
dispute,2,2,
chargeback,2,2,
deposit,3,4,1.0
";

    fn sequential_output(input: &str) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut output = Vec::new();
        process_csv_sequential(input.as_bytes(), &mut output)?;
        Ok(output)
    }

    fn parallel_output(input: &str, worker_count: usize) -> Result<Vec<u8>, Box<dyn Error>> {
        let mut output = Vec::new();
        process_csv_with_workers(input.as_bytes(), &mut output, worker_count)?;
        Ok(output)
    }

    #[test]
    fn parallel_processing_matches_sequential_output_at_multiple_worker_counts() {
        let expected = sequential_output(INPUT).unwrap();

        for worker_count in 1..=4 {
            assert_eq!(parallel_output(INPUT, worker_count).unwrap(), expected);
        }
    }

    #[test]
    fn default_parallel_processing_matches_sequential_output() {
        let expected = sequential_output(INPUT).unwrap();
        let mut output = Vec::new();

        process_csv(INPUT.as_bytes(), &mut output).unwrap();

        assert_eq!(output, expected);
    }

    #[test]
    fn process_errors_preserve_their_categories() {
        let mut output = Vec::new();
        let input_error = process_csv_sequential(
            "type,client,tx,amount\ndeposit,1,1,invalid\n".as_bytes(),
            &mut output,
        )
        .unwrap_err();
        assert!(matches!(input_error, ProcessError::Input(_)));
        assert!(input_error.source().is_some());

        let engine_error = process_csv_sequential(
            "type,client,tx,amount\n\
             deposit,1,1,17014118346046923173168730371588410.5727\n\
             deposit,1,2,0.0001\n"
                .as_bytes(),
            &mut output,
        )
        .unwrap_err();
        assert!(matches!(engine_error, ProcessError::Engine(_)));
        assert!(engine_error.source().is_some());

        let worker_count_error =
            process_csv_with_workers(INPUT.as_bytes(), &mut output, 0).unwrap_err();
        assert!(matches!(
            worker_count_error,
            ProcessError::InvalidWorkerCount {
                requested: 0,
                maximum: MAX_WORKER_COUNT
            }
        ));
        assert_eq!(
            worker_count_error.to_string(),
            "worker count must be between 1 and 256, found 0"
        );
        assert!(worker_count_error.source().is_none());

        let worker_error = ProcessError::Worker(io::Error::other("worker failed"));
        assert_eq!(
            worker_error.to_string(),
            "parallel worker failed: worker failed"
        );
        assert!(worker_error.source().is_some());

        let output_error =
            process_csv_sequential(INPUT.as_bytes(), &mut OutputFailingWriter(Vec::new()))
                .unwrap_err();
        assert!(matches!(output_error, ProcessError::Output(_)));
        assert!(output_error.to_string().starts_with("output failed:"));
        assert!(output_error.source().is_some());
    }

    #[test]
    fn rejects_invalid_worker_counts_without_reading_or_writing() {
        for worker_count in [0, MAX_WORKER_COUNT + 1, usize::MAX] {
            let mut output = Vec::new();
            let error = process_csv_with_workers("not CSV".as_bytes(), &mut output, worker_count)
                .unwrap_err();

            assert!(matches!(error, ProcessError::InvalidWorkerCount { .. }));
            assert_eq!(
                error.to_string(),
                format!(
                    "worker count must be between 1 and {MAX_WORKER_COUNT}, found {worker_count}"
                )
            );
            assert!(output.is_empty());
        }
    }

    #[test]
    fn parallel_processing_does_not_write_partial_output_on_input_error() {
        let input = "\
type,client,tx,amount
deposit,1,1,1.0
deposit,2,2,1.23456
";
        let mut output = Vec::new();

        assert!(process_csv_with_workers(input.as_bytes(), &mut output, 2).is_err());
        assert!(output.is_empty());
    }

    #[test]
    fn reports_the_earliest_error_across_parser_and_workers() {
        let input = "\
type,client,tx,amount
deposit,1,1,17014118346046923173168730371588410.5727
deposit,1,2,0.0001
deposit,2,3,invalid
";
        let mut output = Vec::new();

        let error = process_csv_with_workers(input.as_bytes(), &mut output, 2).unwrap_err();

        assert!(error.to_string().contains("balance is out of range"));
        assert!(output.is_empty());
    }

    #[test]
    fn worker_errors_do_not_deadlock_a_full_dispatch_queue() {
        let mut input = String::from(
            "\
type,client,tx,amount
deposit,1,1,17014118346046923173168730371588410.5727
deposit,1,2,0.0001
",
        );
        for tx in 3..=2_000 {
            writeln!(input, "deposit,1,{tx},0.0001").unwrap();
        }
        let mut output = Vec::new();

        let error = process_csv_with_workers(input.as_bytes(), &mut output, 1).unwrap_err();

        assert!(error.to_string().contains("balance is out of range"));
        assert!(output.is_empty());
    }

    #[test]
    fn worker_error_stops_parsing_before_the_end_of_a_large_input() {
        let mut input = String::from(
            "\
type,client,tx,amount
deposit,1,1,17014118346046923173168730371588410.5727
deposit,1,2,0.0001
",
        );
        for tx in 3..=100_000 {
            writeln!(input, "deposit,1,{tx},0.0001").unwrap();
        }
        let input_len = input.len();
        let bytes_read = Arc::new(AtomicUsize::new(0));
        let reader = CountingReader {
            input: Cursor::new(input.into_bytes()),
            bytes_read: Arc::clone(&bytes_read),
        };
        let mut output = Vec::new();

        let error = process_csv_with_workers(reader, &mut output, 1).unwrap_err();

        assert!(matches!(error, ProcessError::Engine(_)));
        assert!(bytes_read.load(Ordering::Relaxed) < input_len);
        assert!(output.is_empty());
    }

    #[test]
    fn reports_the_dispatch_failure_when_a_worker_stops_mid_batch() {
        let (sender, receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        drop(receiver);
        let (failure_sender, failures) = mpsc::channel();
        drop(failure_sender);
        let workers = Workers {
            senders: vec![sender],
            handles: Vec::new(),
            failures,
            worker_count: NonZeroUsize::new(1).unwrap(),
        };
        let mut input = String::from("type,client,tx,amount\n");
        for tx in 1..=WORK_BATCH_SIZE {
            writeln!(input, "deposit,1,{tx},1.0").unwrap();
        }
        let mut output = Vec::new();

        let error = process_parallel(
            read_transactions(input.as_bytes()).unwrap(),
            &mut output,
            workers,
        )
        .unwrap_err();

        assert_eq!(
            error.to_string(),
            "parallel worker failed: payment worker 0 stopped accepting transactions"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn reports_the_dispatch_failure_when_flushing_a_partial_batch() {
        let (sender, receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        drop(receiver);
        let (failure_sender, failures) = mpsc::channel();
        drop(failure_sender);
        let workers = Workers {
            senders: vec![sender],
            handles: Vec::new(),
            failures,
            worker_count: NonZeroUsize::new(1).unwrap(),
        };
        let mut output = Vec::new();

        let transactions =
            read_transactions("type,client,tx,amount\ndeposit,1,1,1.0\n".as_bytes()).unwrap();
        let error = process_parallel(transactions, &mut output, workers).unwrap_err();

        assert_eq!(
            error.to_string(),
            "parallel worker failed: payment worker 0 stopped accepting transactions"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn reports_a_panicked_worker() {
        let (sender, receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        let handle = thread::spawn(move || -> WorkerOutcome {
            drop(receiver);
            panic!("worker panic");
        });
        let (failure_sender, failures) = mpsc::channel();
        drop(failure_sender);
        let workers = Workers {
            senders: vec![sender],
            handles: vec![handle],
            failures,
            worker_count: NonZeroUsize::new(1).unwrap(),
        };
        let transactions = read_transactions("type,client,tx,amount\n".as_bytes()).unwrap();
        let mut output = Vec::new();

        let error = process_parallel(transactions, &mut output, workers).unwrap_err();

        assert_eq!(
            error.to_string(),
            "parallel worker failed: a payment worker stopped unexpectedly"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn a_stopped_worker_does_not_mask_an_earlier_input_error() {
        let (sender, receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        drop(receiver);
        let (failure_sender, failures) = mpsc::channel();
        drop(failure_sender);
        let workers = Workers {
            senders: vec![sender],
            handles: Vec::new(),
            failures,
            worker_count: NonZeroUsize::new(1).unwrap(),
        };
        let mut output = Vec::new();
        let mut input = String::from("type,client,tx,amount\n");
        for tx in 1..=10 {
            writeln!(input, "deposit,1,{tx},1.0").unwrap();
        }
        writeln!(input, "deposit,1,11,1.23456").unwrap();

        let error = process_parallel(
            read_transactions(input.as_bytes()).unwrap(),
            &mut output,
            workers,
        )
        .unwrap_err();

        assert!(
            error.to_string().contains("4 decimal places"),
            "unexpected error: {error}"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn a_stopped_worker_does_not_mask_another_workers_engine_error() {
        let (active_sender, active_receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        let (failure_sender, failures) = mpsc::channel();
        let active_failure_sender = failure_sender.clone();
        let active_handle =
            thread::spawn(move || run_worker(active_receiver, &active_failure_sender));
        let (stopped_sender, stopped_receiver) = mpsc::sync_channel(WORK_QUEUE_CAPACITY);
        drop(stopped_receiver);
        drop(failure_sender);
        let workers = Workers {
            senders: vec![active_sender, stopped_sender],
            handles: vec![active_handle],
            failures,
            worker_count: NonZeroUsize::new(2).unwrap(),
        };
        let mut output = Vec::new();
        let input = "\
type,client,tx,amount
deposit,0,1,17014118346046923173168730371588410.5727
deposit,0,2,0.0001
";

        let error = process_parallel(
            read_transactions(input.as_bytes()).unwrap(),
            &mut output,
            workers,
        )
        .unwrap_err();

        assert!(error.to_string().contains("balance is out of range"));
        assert!(output.is_empty());
    }

    #[test]
    fn client_modulo_selects_a_stable_worker() {
        let worker_count = NonZeroUsize::new(4).unwrap();
        assert_eq!(worker_index(0, worker_count), 0);
        assert_eq!(worker_index(7, worker_count), 3);
        assert_eq!(worker_index(7, worker_count), worker_index(7, worker_count));
    }
}
