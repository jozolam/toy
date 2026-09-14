use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const SAMPLE_INPUT: &str = "\
type, client, tx, amount
deposit, 1, 1, 1.0
deposit, 2, 2, 2.0
deposit, 1, 3, 2.0
withdrawal, 1, 4, 1.5
withdrawal, 2, 5, 3.0
";

const EXPECTED_OUTPUT: &str =
    "client,available,held,total,locked\n1,1.5,0.0,1.5,false\n2,2.0,0.0,2.0,false\n";

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "simple-toy-payment-engine-{}-{timestamp}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binary_command() -> Command {
    Command::new(env!("CARGO_BIN_EXE_simple_toy_payment_engine"))
}

fn assert_failure_without_output(result: &Output, expected_error: &str) {
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(expected_error),
        "unexpected error: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn cargo_run_command_writes_the_expected_accounts_csv() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    let output_path = directory.path().join("accounts.csv");
    fs::write(&input_path, SAMPLE_INPUT).unwrap();

    let output_file = File::create(&output_path).unwrap();
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let result = Command::new(cargo)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("CARGO_TARGET_DIR", directory.path().join("target"))
        .args(["run", "--quiet", "--offline", "--"])
        .arg(&input_path)
        .stdout(Stdio::from(output_file))
        .output()
        .unwrap();

    assert!(
        result.status.success(),
        "cargo run failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(output_path).unwrap(), EXPECTED_OUTPUT);
}

#[test]
fn command_rejects_invalid_input_without_writing_partial_output() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "type,client,tx,amount\ndeposit,1,1,1.0\ndeposit,1,2,1.23456\n",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert_failure_without_output(&result, "4 decimal places");
}

#[test]
fn command_reports_usage_without_an_input_path() {
    let result = binary_command().output().unwrap();

    assert_failure_without_output(&result, "usage:");
}

#[test]
fn command_reports_usage_when_extra_arguments_are_provided() {
    let result = binary_command()
        .args(["transactions.csv", "unexpected.csv"])
        .output()
        .unwrap();

    assert_failure_without_output(&result, "usage:");
}

#[test]
fn command_reports_a_missing_input_file() {
    let directory = TestDirectory::new().unwrap();
    let missing_path = directory.path().join("missing.csv");

    let result = binary_command().arg(&missing_path).output().unwrap();

    assert_failure_without_output(&result, "could not open");
    assert!(String::from_utf8_lossy(&result.stderr).contains("missing.csv"));
}

#[test]
fn command_reports_a_directory_input_path() {
    let directory = TestDirectory::new().unwrap();

    let result = binary_command().arg(directory.path()).output().unwrap();

    assert_failure_without_output(&result, "is a directory");
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains(directory.path().to_str().unwrap())
    );
}

#[test]
fn command_does_not_panic_when_standard_error_is_unwritable() {
    let directory = TestDirectory::new().unwrap();
    let read_only_path = directory.path().join("read-only-stderr");
    fs::write(&read_only_path, "not writable through this descriptor").unwrap();
    let read_only_stderr = File::open(read_only_path).unwrap();
    let missing_path = directory.path().join("missing.csv");

    let status = binary_command()
        .arg(missing_path)
        .stderr(Stdio::from(read_only_stderr))
        .status()
        .unwrap();

    assert_eq!(status.code(), Some(1));
}

#[test]
fn command_rejects_invalid_headers_without_writing_output() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(&input_path, "kind,client,tx,amount\ndeposit,1,1,1.0\n").unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert_failure_without_output(&result, "invalid CSV headers");
}

#[test]
fn command_writes_headers_for_an_empty_transaction_stream() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(&input_path, "type,client,tx,amount\n").unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n"
    );
}

#[test]
fn command_reports_balance_overflow_without_writing_output() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,17014118346046923173168730371588410.5727
deposit,1,2,0.0001
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert_failure_without_output(&result, "balance is out of range");
}

#[test]
fn command_holds_funds_for_dispute_transactions() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,1.0
dispute,1,1,0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,0.0,1.0,1.0,false\n"
    );
}

#[test]
fn command_preserves_balances_when_available_funds_are_insufficient() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,10.0
deposit,1,2,5.0
dispute,1,1,0
withdrawal,1,3,7.0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,5.0,10.0,15.0,false\n"
    );
}

#[test]
fn command_releases_held_funds_for_resolved_disputes() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
withdrawal,1,2,2.0
dispute,1,1,
resolve,1,1,
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,3.0,0.0,3.0,false\n"
    );
}

#[test]
fn command_withdraws_held_funds_and_locks_the_account_on_chargeback() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1,
chargeback,1,1,
deposit,1,2,3.0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,0.0,0.0,0.0,true\n"
    );
}

#[test]
fn command_rejects_a_dispute_of_a_withdrawal() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,10.0
withdrawal,1,2,10.0
dispute,1,2
chargeback,1,2
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,0.0,0.0,0.0,false\n"
    );
}

#[test]
fn command_rejects_duplicate_financial_ids_across_clients() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,2,2.0
deposit,2,1,10.0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,5.0,0.0,5.0,false\n2,2.0,0.0,2.0,false\n"
    );
}

#[test]
fn command_does_not_emit_an_account_for_a_duplicate_only_client() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,1,10.0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,5.0,0.0,5.0,false\n"
    );
}

#[test]
fn command_reports_a_negative_total_after_chargeback_of_spent_funds() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,10.0
withdrawal,1,2,10.0
dispute,1,1
chargeback,1,1
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,-10.0,0.0,-10.0,true\n"
    );
}

#[test]
fn command_creates_accounts_only_for_clients_with_a_financial_reference() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
withdrawal,1,1,5.0
dispute,2,99
resolve,3,99
chargeback,4,99
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,0.0,0.0,0.0,false\n"
    );
}

#[test]
fn command_ignores_resolve_and_chargeback_without_an_active_dispute() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,999,
resolve,1,1,
chargeback,1,1,
deposit,1,2,1.0
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,6.0,0.0,6.0,false\n"
    );
}

#[test]
fn command_accepts_a_lifecycle_row_without_the_amount_column() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1
",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert!(result.status.success());
    assert!(result.stderr.is_empty());
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        "client,available,held,total,locked\n1,0.0,5.0,5.0,false\n"
    );
}

#[test]
fn command_enforces_type_specific_amount_presence() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    let cases = [
        ("type,client,tx,amount\ndeposit,1,1,\n", "require an amount"),
        (
            "type,client,tx,amount\ndispute,1,1,1.0\n",
            "must be empty or zero",
        ),
    ];

    for (input, expected_error) in cases {
        fs::write(&input_path, input).unwrap();
        let result = binary_command().arg(&input_path).output().unwrap();
        assert_failure_without_output(&result, expected_error);
    }
}

#[test]
fn command_rejects_structural_and_textual_csv_errors() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    let cases: [&[u8]; 7] = [
        b"type,client,tx,amount\ndeposit,1,1\n",
        b"type,client,tx,amount\ndeposit,1,1,1.0,extra\n",
        b"type,client,tx,amount\nrandom,1,1,1.0\n",
        b"type,client,tx,amount\ndeposit,client,1,1.0\n",
        b"type,client,tx,amount\ndeposit,1,tx,1.0\n",
        b"type,client,tx,amount\ndeposit,1,1,-1.0\n",
        b"type,client,tx,amount\ndeposit,1,1,\xff\n",
    ];

    for input in cases {
        fs::write(&input_path, input).unwrap();
        let result = binary_command().arg(&input_path).output().unwrap();
        assert_failure_without_output(&result, "invalid CSV");
    }
}

#[test]
fn command_reports_the_position_of_an_extra_field() {
    let directory = TestDirectory::new().unwrap();
    let input_path = directory.path().join("transactions.csv");
    fs::write(
        &input_path,
        "type,client,tx,amount\ndeposit,1,1,1.0,extra\n",
    )
    .unwrap();

    let result = binary_command().arg(input_path).output().unwrap();

    assert_failure_without_output(&result, "record 1 (line: 2, byte: 22)");
}
