use simple_toy_payment_engine::process_csv_sequential;
use std::error::Error;
use std::fmt::Write;
use std::time::{Duration, Instant};

const ORIGINAL_TRANSACTION_COUNT: u32 = 100_000;
const CLIENT_COUNT: u16 = 100;
const MEASURED_RUNS: u32 = 3;

fn generate_input() -> Result<String, std::fmt::Error> {
    let mut input = String::from("type,client,tx,amount\n");

    for tx in 1..=ORIGINAL_TRANSACTION_COUNT {
        let client = ((tx - 1) % u32::from(CLIENT_COUNT)) + 1;
        writeln!(input, "deposit,{client},{tx},1.0")?;
        writeln!(input, "dispute,{client},{tx},")?;
        writeln!(input, "resolve,{client},{tx},")?;
    }

    Ok(input)
}

fn run(input: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut output = Vec::new();
    process_csv_sequential(input.as_bytes(), &mut output)?;
    Ok(output)
}

fn measure(input: &str) -> Result<Duration, Box<dyn Error>> {
    run(input)?;

    let started = Instant::now();
    for _ in 0..MEASURED_RUNS {
        run(input)?;
    }

    Ok(started.elapsed() / MEASURED_RUNS)
}

fn main() -> Result<(), Box<dyn Error>> {
    let input = generate_input()?;
    let average = measure(&input)?;
    let output = run(&input)?;
    let output_rows = std::str::from_utf8(&output)?.lines().count();
    let expected_rows = usize::from(CLIENT_COUNT) + 1;

    if output_rows != expected_rows {
        return Err(format!("expected {expected_rows} output rows, found {output_rows}").into());
    }

    let event_count = ORIGINAL_TRANSACTION_COUNT * 3;
    let events_per_second = f64::from(event_count) / average.as_secs_f64();
    println!(
        "transaction lookup: {event_count} events, {CLIENT_COUNT} clients, \
         {MEASURED_RUNS} runs, {average:.3?} average, \
         {events_per_second:.0} events/second"
    );

    Ok(())
}
