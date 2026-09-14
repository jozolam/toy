use simple_toy_payment_engine::{process_csv_sequential, process_csv_with_workers};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::fmt::Write as _;
use std::str::FromStr;

const CLIENT_COUNT: u16 = 37;
const ROWS_PER_STREAM: u32 = 3_000;
const SEEDS: std::ops::RangeInclusive<u64> = 1..=40;
const WORKER_COUNTS: [usize; 5] = [1, 2, 3, 5, 8];

struct Generator(u64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ModelAccount {
    available: i128,
    held: i128,
    locked: bool,
}

#[derive(Clone, Copy)]
struct ModelDeposit {
    amount: i128,
    disputed: bool,
}

impl Generator {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_value(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Builds a deterministic transaction stream whose dispute, resolve, and
/// chargeback rows reference an earlier transaction of the same client, so the
/// complete dispute lifecycle is exercised instead of only rejected lookups.
fn transaction_stream(seed: u64) -> String {
    let mut generator = Generator::new(seed);
    let mut input = String::from("type,client,tx,amount\n");
    let mut latest_financial_tx = vec![1_u32; usize::from(CLIENT_COUNT)];

    for tx in 1..=ROWS_PER_STREAM {
        let value = generator.next_value();
        let client = u16::try_from(value % u64::from(CLIENT_COUNT)).unwrap_or(0);
        let slot = usize::from(client);
        let whole = value % 1_000;
        let fraction = value % 10_000;
        let reference = latest_financial_tx[slot];

        let row = match value % 100 {
            0..=49 => {
                latest_financial_tx[slot] = tx;
                format!("deposit,{client},{tx},{whole}.{fraction:04}")
            }
            50..=69 => {
                latest_financial_tx[slot] = tx;
                format!("withdrawal,{client},{tx},{whole}.{fraction:04}")
            }
            70..=84 => format!("dispute,{client},{reference},"),
            85..=94 => format!("resolve,{client},{reference},"),
            _ => format!("chargeback,{client},{reference},"),
        };
        let _ = writeln!(input, "{row}");
    }

    input
}

fn duplicate_transaction_stream(seed: u64, id_space: u32) -> String {
    let mut generator = Generator::new(seed);
    let mut input = String::from("type,client,tx,amount\n");
    let mut latest_financial_tx = vec![1_u32; usize::from(CLIENT_COUNT)];

    for _ in 0..ROWS_PER_STREAM {
        let value = generator.next_value();
        let client = u16::try_from(value % u64::from(CLIENT_COUNT)).unwrap_or(0);
        let slot = usize::from(client);
        let tx = u32::try_from(value % u64::from(id_space)).unwrap_or(0) + 1;
        let whole = value % 1_000;
        let fraction = value % 10_000;
        let reference = latest_financial_tx[slot];

        let row = match value % 100 {
            0..=49 => {
                latest_financial_tx[slot] = tx;
                format!("deposit,{client},{tx},{whole}.{fraction:04}")
            }
            50..=69 => {
                latest_financial_tx[slot] = tx;
                format!("withdrawal,{client},{tx},{whole}.{fraction:04}")
            }
            70..=84 => format!("dispute,{client},{reference},"),
            85..=94 => format!("resolve,{client},{reference},"),
            _ => format!("chargeback,{client},{reference},"),
        };
        let _ = writeln!(input, "{row}");
    }

    input
}

fn accounts(result: Result<Vec<u8>, Box<dyn Error>>) -> String {
    match result {
        Ok(output) => String::from_utf8_lossy(&output).into_owned(),
        Err(error) => panic!("processing failed: {error}"),
    }
}

fn sequential_accounts(input: &str) -> String {
    accounts((|| {
        let mut output = Vec::new();
        process_csv_sequential(input.as_bytes(), &mut output)?;
        Ok(output)
    })())
}

fn parallel_accounts(input: &str, worker_count: usize) -> String {
    accounts((|| {
        let mut output = Vec::new();
        process_csv_with_workers(input.as_bytes(), &mut output, worker_count)?;
        Ok(output)
    })())
}

/// Converts a formatted output amount back to its four-decimal scaled integer.
fn scaled(value: &str) -> i128 {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    let mut digits = fraction.to_owned();
    while digits.len() < 4 {
        digits.push('0');
    }

    let parse = |field: &str| match field.parse::<i128>() {
        Ok(parsed) => parsed,
        Err(error) => panic!("`{value}` is not a decimal amount: {error}"),
    };
    let magnitude = parse(whole.trim_start_matches('-')) * 10_000 + parse(&digits);

    if whole.starts_with('-') {
        -magnitude
    } else {
        magnitude
    }
}

fn parse<T>(value: &str) -> T
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    match value.parse() {
        Ok(parsed) => parsed,
        Err(error) => panic!("could not parse `{value}`: {error}"),
    }
}

fn model_deposit(
    accounts: &mut BTreeMap<u16, ModelAccount>,
    deposits: &mut HashMap<(u16, u32), ModelDeposit>,
    client: u16,
    tx: u32,
    amount: i128,
) {
    let account = accounts.entry(client).or_default();
    if !account.locked {
        account.available += amount;
        deposits.entry((client, tx)).or_insert(ModelDeposit {
            amount,
            disputed: false,
        });
    }
}

fn model_withdrawal(accounts: &mut BTreeMap<u16, ModelAccount>, client: u16, amount: i128) {
    let account = accounts.entry(client).or_default();
    if !account.locked && account.available >= amount {
        account.available -= amount;
    }
}

fn model_dispute(
    accounts: &mut BTreeMap<u16, ModelAccount>,
    deposits: &mut HashMap<(u16, u32), ModelDeposit>,
    client: u16,
    tx: u32,
) {
    let Some(account) = accounts.get_mut(&client) else {
        return;
    };
    let Some(deposit) = deposits.get_mut(&(client, tx)) else {
        return;
    };
    if account.locked || deposit.disputed {
        return;
    }
    account.available -= deposit.amount;
    account.held += deposit.amount;
    deposit.disputed = true;
}

fn model_resolve(
    accounts: &mut BTreeMap<u16, ModelAccount>,
    deposits: &mut HashMap<(u16, u32), ModelDeposit>,
    client: u16,
    tx: u32,
) {
    let Some(account) = accounts.get_mut(&client) else {
        return;
    };
    let Some(deposit) = deposits.get_mut(&(client, tx)) else {
        return;
    };
    if account.locked || !deposit.disputed {
        return;
    }
    account.available += deposit.amount;
    account.held -= deposit.amount;
    deposit.disputed = false;
}

fn model_chargeback(
    accounts: &mut BTreeMap<u16, ModelAccount>,
    deposits: &mut HashMap<(u16, u32), ModelDeposit>,
    client: u16,
    tx: u32,
) {
    let Some(account) = accounts.get_mut(&client) else {
        return;
    };
    let Some(deposit) = deposits.get_mut(&(client, tx)) else {
        return;
    };
    if account.locked || !deposit.disputed {
        return;
    }
    account.held -= deposit.amount;
    account.locked = true;
    deposit.disputed = false;
}

fn reference_accounts(input: &str) -> BTreeMap<u16, ModelAccount> {
    let mut accounts = BTreeMap::<u16, ModelAccount>::new();
    let mut deposits = HashMap::<(u16, u32), ModelDeposit>::new();
    let mut financial_transaction_ids = HashSet::new();

    for row in input.lines().skip(1) {
        let fields: Vec<&str> = row.split(',').collect();
        let kind = fields[0];
        let client = parse(fields[1]);
        let tx = parse(fields[2]);
        if matches!(kind, "deposit" | "withdrawal") && !financial_transaction_ids.insert(tx) {
            continue;
        }

        match kind {
            "deposit" => model_deposit(&mut accounts, &mut deposits, client, tx, scaled(fields[3])),
            "withdrawal" => model_withdrawal(&mut accounts, client, scaled(fields[3])),
            "dispute" => model_dispute(&mut accounts, &mut deposits, client, tx),
            "resolve" => model_resolve(&mut accounts, &mut deposits, client, tx),
            "chargeback" => model_chargeback(&mut accounts, &mut deposits, client, tx),
            _ => panic!("generator produced unsupported transaction type `{kind}`"),
        }
    }

    accounts
}

fn parsed_accounts(output: &str) -> BTreeMap<u16, ModelAccount> {
    output
        .lines()
        .skip(1)
        .map(|row| {
            let fields: Vec<&str> = row.split(',').collect();
            (
                parse(fields[0]),
                ModelAccount {
                    available: scaled(fields[1]),
                    held: scaled(fields[2]),
                    locked: parse(fields[4]),
                },
            )
        })
        .collect()
}

#[test]
fn parallel_processing_matches_sequential_output_for_randomized_streams() {
    for seed in SEEDS {
        let input = transaction_stream(seed);
        let expected = sequential_accounts(&input);

        assert!(
            expected.lines().count() > 1,
            "seed {seed} produced no accounts"
        );
        for worker_count in WORKER_COUNTS {
            assert_eq!(
                parallel_accounts(&input, worker_count),
                expected,
                "seed {seed} disagreed at {worker_count} workers"
            );
        }
    }
}

#[test]
fn reported_totals_always_equal_available_plus_held() {
    for seed in SEEDS {
        let accounts = sequential_accounts(&transaction_stream(seed));

        for row in accounts.lines().skip(1) {
            let fields: Vec<&str> = row.split(',').collect();
            assert_eq!(fields.len(), 5, "unexpected row `{row}`");
            assert_eq!(
                scaled(fields[1]) + scaled(fields[2]),
                scaled(fields[3]),
                "seed {seed} row `{row}`"
            );
        }
    }
}

#[test]
fn sequential_processing_matches_an_independent_reference_model() {
    for seed in SEEDS {
        let input = transaction_stream(seed);
        assert_eq!(
            parsed_accounts(&sequential_accounts(&input)),
            reference_accounts(&input),
            "seed {seed} differed from the reference model"
        );
    }
}

#[test]
fn global_duplicate_financial_ids_match_all_processing_paths() {
    let input = "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,2,2.0
deposit,2,1,10.0
withdrawal,3,2,1.0
";
    let expected = reference_accounts(input);
    let sequential = sequential_accounts(input);

    assert_eq!(parsed_accounts(&sequential), expected);
    for worker_count in WORKER_COUNTS {
        assert_eq!(parallel_accounts(input, worker_count), sequential);
    }
}

#[test]
fn duplicate_collision_streams_match_reference_and_parallel_processing() {
    for (collision_rate, id_space) in [("dense", 97), ("mixed", ROWS_PER_STREAM / 2)] {
        for seed in SEEDS {
            let input = duplicate_transaction_stream(seed, id_space);
            let expected = reference_accounts(&input);
            let sequential = sequential_accounts(&input);

            assert_eq!(
                parsed_accounts(&sequential),
                expected,
                "{collision_rate} seed {seed} differed from the duplicate-aware reference model"
            );
            for worker_count in WORKER_COUNTS {
                assert_eq!(
                    parallel_accounts(&input, worker_count),
                    sequential,
                    "{collision_rate} seed {seed} disagreed at {worker_count} workers"
                );
            }
        }
    }
}
