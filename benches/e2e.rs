use simple_toy_payment_engine::{process_csv_sequential, process_csv_with_workers};
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_TRANSACTION_COUNT: u32 = 250_000;
const CLIENT_COUNT: u16 = 10_000;
const MEASURED_RUNS: u32 = 5;
const DEFAULT_WORKER_COUNT: usize = 2;

struct BenchmarkFiles {
    directory: PathBuf,
    input: PathBuf,
    sequential_output: PathBuf,
    parallel_output: PathBuf,
}

impl BenchmarkFiles {
    fn create() -> Result<Self, Box<dyn Error>> {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "simple-toy-payment-engine-benchmark-{}-{timestamp}",
                std::process::id()
            ));
        fs::create_dir(&directory)?;

        Ok(Self {
            input: directory.join("transactions.csv"),
            sequential_output: directory.join("sequential-accounts.csv"),
            parallel_output: directory.join("parallel-accounts.csv"),
            directory,
        })
    }
}

impl Drop for BenchmarkFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn generate_transactions(path: &Path, transaction_count: u32) -> Result<(), Box<dyn Error>> {
    let mut writer = BufWriter::new(File::create(path)?);
    writeln!(writer, "type,client,tx,amount")?;

    for tx in 1..=transaction_count {
        let client = ((tx - 1) % u32::from(CLIENT_COUNT)) + 1;
        let transaction_type = if tx <= u32::from(CLIENT_COUNT) || tx % 2 == 0 {
            "deposit"
        } else {
            "withdrawal"
        };
        let amount = if transaction_type == "deposit" {
            "1.0000"
        } else {
            "0.5000"
        };
        writeln!(writer, "{transaction_type},{client},{tx},{amount}")?;
    }

    writer.flush()?;
    Ok(())
}

fn run_sequential(input_path: &Path, output_path: &Path) -> Result<(), Box<dyn Error>> {
    let input = File::open(input_path)?;
    let mut output = BufWriter::new(File::create(output_path)?);
    process_csv_sequential(input, &mut output)?;
    Ok(())
}

fn run_parallel(
    worker_count: usize,
    input_path: &Path,
    output_path: &Path,
) -> Result<(), Box<dyn Error>> {
    let input = File::open(input_path)?;
    let mut output = BufWriter::new(File::create(output_path)?);
    process_csv_with_workers(input, &mut output, worker_count)?;
    Ok(())
}

fn measure<F>(mut operation: F) -> Result<Duration, Box<dyn Error>>
where
    F: FnMut() -> Result<(), Box<dyn Error>>,
{
    operation()?;

    let started = Instant::now();
    for _ in 0..MEASURED_RUNS {
        operation()?;
    }

    Ok(started.elapsed() / MEASURED_RUNS)
}

fn validate_output(files: &BenchmarkFiles, transaction_count: u32) -> Result<(), Box<dyn Error>> {
    let sequential = fs::read(&files.sequential_output)?;
    let parallel = fs::read(&files.parallel_output)?;
    if sequential != parallel {
        return Err("sequential and parallel output differ".into());
    }

    let line_count =
        BufReader::new(parallel.as_slice())
            .lines()
            .try_fold(0_usize, |count, line| {
                line?;
                Ok::<_, std::io::Error>(count + 1)
            })?;
    let active_clients = transaction_count.min(u32::from(CLIENT_COUNT));
    let expected = usize::try_from(active_clients)? + 1;

    if line_count != expected {
        return Err(format!("expected {expected} output lines, found {line_count}").into());
    }

    Ok(())
}

fn benchmark_worker_count() -> Result<usize, Box<dyn Error>> {
    match std::env::var("PAYMENT_BENCH_WORKERS") {
        Ok(value) => Ok(value.parse()?),
        Err(std::env::VarError::NotPresent) => Ok(std::thread::available_parallelism()?
            .get()
            .min(DEFAULT_WORKER_COUNT)),
        Err(error) => Err(error.into()),
    }
}

fn benchmark_transaction_count() -> Result<u32, Box<dyn Error>> {
    match std::env::var("PAYMENT_BENCH_TRANSACTIONS") {
        Ok(value) => Ok(value.parse()?),
        Err(std::env::VarError::NotPresent) => Ok(DEFAULT_TRANSACTION_COUNT),
        Err(error) => Err(error.into()),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let files = BenchmarkFiles::create()?;
    let transaction_count = benchmark_transaction_count()?;
    generate_transactions(&files.input, transaction_count)?;
    let worker_count = benchmark_worker_count()?;

    let sequential_average = measure(|| run_sequential(&files.input, &files.sequential_output))?;
    let parallel_average =
        measure(|| run_parallel(worker_count, &files.input, &files.parallel_output))?;
    validate_output(&files, transaction_count)?;

    let sequential_rate = f64::from(transaction_count) / sequential_average.as_secs_f64();
    let parallel_rate = f64::from(transaction_count) / parallel_average.as_secs_f64();
    let speedup = sequential_average.as_secs_f64() / parallel_average.as_secs_f64();
    println!(
        "sequential: {transaction_count} transactions, {CLIENT_COUNT} clients, \
         {MEASURED_RUNS} runs, {sequential_average:.3?} average, \
         {sequential_rate:.0} transactions/second"
    );
    println!(
        "parallel ({worker_count} workers): {transaction_count} transactions, \
         {CLIENT_COUNT} clients, {MEASURED_RUNS} runs, {parallel_average:.3?} average, \
         {parallel_rate:.0} transactions/second"
    );
    println!("parallel speedup: {speedup:.2}x");

    Ok(())
}
