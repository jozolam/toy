use simple_toy_payment_engine::{PaymentEngine, read_transactions, write_accounts};
use std::error::Error;
use std::fmt::Write;
use std::hint::black_box;
use std::time::{Duration, Instant};

const CLIENT_COUNT: u16 = 50_000;
const MEASURED_RUNS: u32 = 5;

fn build_engine() -> Result<PaymentEngine, Box<dyn Error>> {
    let mut input = String::from("type,client,tx,amount\n");
    for client in 1..=CLIENT_COUNT {
        writeln!(input, "deposit,{client},{client},1234.5678")?;
    }

    let mut engine = PaymentEngine::new();
    for transaction in read_transactions(input.as_bytes())? {
        engine.process(transaction?)?;
    }
    Ok(engine)
}

fn run(engine: &PaymentEngine) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut output = Vec::new();
    write_accounts(&mut output, engine.accounts())?;
    Ok(output)
}

fn measure(engine: &PaymentEngine) -> Result<Duration, Box<dyn Error>> {
    black_box(run(engine)?);

    let started = Instant::now();
    for _ in 0..MEASURED_RUNS {
        black_box(run(engine)?);
    }

    Ok(started.elapsed() / MEASURED_RUNS)
}

fn main() -> Result<(), Box<dyn Error>> {
    let engine = build_engine()?;
    let average = measure(&engine)?;
    let output = run(&engine)?;
    let output_rows = std::str::from_utf8(&output)?.lines().count();
    let expected_rows = usize::from(CLIENT_COUNT) + 1;

    if output_rows != expected_rows {
        return Err(format!("expected {expected_rows} output rows, found {output_rows}").into());
    }

    let rows_per_second = f64::from(CLIENT_COUNT) / average.as_secs_f64();
    println!(
        "output: {CLIENT_COUNT} accounts, {MEASURED_RUNS} runs, \
         {average:.3?} average, {rows_per_second:.0} rows/second, {} bytes",
        output.len()
    );

    Ok(())
}
