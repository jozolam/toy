use simple_toy_payment_engine::read_transactions;
use std::error::Error;
use std::fmt::Write;
use std::hint::black_box;
use std::time::{Duration, Instant};

const TRANSACTION_COUNT: u32 = 500_000;
const CLIENT_COUNT: u16 = 10_000;
const MEASURED_RUNS: u32 = 5;

fn generate_input() -> Result<String, std::fmt::Error> {
    let mut input = String::from("type,client,tx,amount\n");

    for tx in 1..=TRANSACTION_COUNT {
        let client = ((tx - 1) % u32::from(CLIENT_COUNT)) + 1;
        writeln!(input, "deposit,{client},{tx},1.2345")?;
    }

    Ok(input)
}

fn run(input: &str) -> Result<usize, Box<dyn Error>> {
    let mut count = 0;
    for transaction in read_transactions(input.as_bytes())? {
        black_box(transaction?);
        count += 1;
    }
    Ok(count)
}

fn measure(input: &str) -> Result<Duration, Box<dyn Error>> {
    black_box(run(input)?);

    let started = Instant::now();
    for _ in 0..MEASURED_RUNS {
        black_box(run(input)?);
    }

    Ok(started.elapsed() / MEASURED_RUNS)
}

fn main() -> Result<(), Box<dyn Error>> {
    let input = generate_input()?;
    let average = measure(&input)?;
    let parsed = run(&input)?;

    if parsed != usize::try_from(TRANSACTION_COUNT)? {
        return Err(format!("expected {TRANSACTION_COUNT} rows, parsed {parsed}").into());
    }

    let rows_per_second = f64::from(TRANSACTION_COUNT) / average.as_secs_f64();
    println!(
        "parsing: {TRANSACTION_COUNT} rows, {MEASURED_RUNS} runs, \
         {average:.3?} average, {rows_per_second:.0} rows/second"
    );

    Ok(())
}
