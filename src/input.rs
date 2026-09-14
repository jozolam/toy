use crate::Amount;
use csv::{ByteRecord, Reader, ReaderBuilder, Trim};
use std::error::Error;
use std::fmt;
use std::io::Read;
use std::str::{self, Utf8Error};

const EXPECTED_HEADERS: [&str; 4] = ["type", "client", "tx", "amount"];
const CSV_BUFFER_CAPACITY: usize = 64 * 1_024;
const MAX_REPORTED_HEADERS: usize = 8;
const MAX_REPORTED_HEADER_BYTES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionType {
    Deposit,
    Withdrawal,
    Dispute,
    Resolve,
    Chargeback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionRejection {
    DuplicateTransactionId,
    NoDisputableOriginal,
    AlreadyDisputed,
    NotUnderDispute,
    AccountLocked,
    InsufficientFunds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionStatus {
    Pending,
    Accepted,
    Rejected(TransactionRejection),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    amount: Amount,
    client: u16,
    tx: u32,
    kind: TransactionType,
    status: TransactionStatus,
    disputed: bool,
}

impl Transaction {
    #[must_use]
    pub fn kind(&self) -> TransactionType {
        self.kind
    }

    #[must_use]
    pub fn client(&self) -> u16 {
        self.client
    }

    #[must_use]
    pub fn tx(&self) -> u32 {
        self.tx
    }

    #[must_use = "transaction amounts must be inspected when present"]
    pub fn amount(&self) -> Option<Amount> {
        match self.kind {
            TransactionType::Deposit | TransactionType::Withdrawal => Some(self.amount),
            TransactionType::Dispute | TransactionType::Resolve | TransactionType::Chargeback => {
                None
            }
        }
    }

    pub(crate) fn is_financial(&self) -> bool {
        matches!(
            self.kind,
            TransactionType::Deposit | TransactionType::Withdrawal
        )
    }

    pub(crate) fn financial_amount(&self) -> Amount {
        debug_assert!(self.is_financial());
        self.amount
    }

    #[must_use]
    pub fn status(&self) -> TransactionStatus {
        self.status
    }

    #[must_use]
    pub fn is_accepted(&self) -> bool {
        self.status == TransactionStatus::Accepted
    }

    pub(crate) fn is_disputable_original(&self) -> bool {
        self.kind == TransactionType::Deposit && self.is_accepted()
    }

    pub(crate) fn is_disputed(&self) -> bool {
        self.disputed
    }

    pub(crate) fn set_disputed(&mut self, disputed: bool) {
        self.disputed = disputed;
    }

    pub(crate) fn accept(&mut self) {
        self.status = TransactionStatus::Accepted;
    }

    pub(crate) fn reject(&mut self, rejection: TransactionRejection) {
        self.status = TransactionStatus::Rejected(rejection);
    }
}

fn parse_transaction(record: &ByteRecord) -> Result<Transaction, InputError> {
    let kind = transaction_type(field(record, 0)?.trim())
        .map_err(|message| invalid_record(record, message))?;
    let client = field(record, 1)?
        .trim()
        .parse()
        .map_err(|_| invalid_record(record, "client must be an unsigned 16-bit integer"))?;
    let tx = field(record, 2)?
        .trim()
        .parse()
        .map_err(|_| invalid_record(record, "tx must be an unsigned 32-bit integer"))?;
    let amount = field(record, 3)?.trim();
    let amount = match kind {
        TransactionType::Deposit | TransactionType::Withdrawal => required_amount(record, amount)?,
        TransactionType::Dispute | TransactionType::Resolve | TransactionType::Chargeback => {
            require_absent_or_zero_amount(record, amount)?;
            Amount::ZERO
        }
    };

    Ok(Transaction {
        amount,
        client,
        tx,
        kind,
        status: TransactionStatus::Pending,
        disputed: false,
    })
}

fn field(record: &ByteRecord, index: usize) -> Result<&str, InputError> {
    let bytes = record.get(index).unwrap_or_default();
    str::from_utf8(bytes).map_err(|source| InputError::InvalidUtf8 {
        location: record_location(record),
        source,
    })
}

fn transaction_type(value: &str) -> Result<TransactionType, &'static str> {
    match value {
        "deposit" => Ok(TransactionType::Deposit),
        "withdrawal" => Ok(TransactionType::Withdrawal),
        "dispute" => Ok(TransactionType::Dispute),
        "resolve" => Ok(TransactionType::Resolve),
        "chargeback" => Ok(TransactionType::Chargeback),
        _ => Err("type must be deposit, withdrawal, dispute, resolve, or chargeback"),
    }
}

fn required_amount(record: &ByteRecord, value: &str) -> Result<Amount, InputError> {
    if value.is_empty() {
        return Err(invalid_record(
            record,
            "deposit and withdrawal transactions require an amount",
        ));
    }

    let amount = parse_amount(record, value)?;
    if amount < Amount::ZERO {
        Err(invalid_record(
            record,
            "deposit and withdrawal amount must not be negative",
        ))
    } else {
        Ok(amount)
    }
}

fn require_absent_or_zero_amount(record: &ByteRecord, value: &str) -> Result<(), InputError> {
    if value.is_empty() {
        return Ok(());
    }

    let amount = parse_amount(record, value)?;
    if amount == Amount::ZERO {
        Ok(())
    } else {
        Err(invalid_record(
            record,
            "dispute, resolve, and chargeback amount must be empty or zero",
        ))
    }
}

fn parse_amount(record: &ByteRecord, value: &str) -> Result<Amount, InputError> {
    value.parse().map_err(|source| InputError::InvalidAmount {
        location: record_location(record),
        source,
    })
}

#[derive(Debug)]
#[non_exhaustive]
pub enum InputError {
    Read(csv::Error),
    InvalidHeaders {
        found: Vec<String>,
    },
    InvalidRecord {
        location: String,
        message: String,
    },
    InvalidAmount {
        location: String,
        source: crate::AmountParseError,
    },
    InvalidUtf8 {
        location: String,
        source: Utf8Error,
    },
    InvalidFieldCount {
        location: String,
        found: usize,
    },
}

impl fmt::Display for InputError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(formatter, "input read failed: {error}"),
            Self::InvalidHeaders { found } => write!(
                formatter,
                "invalid CSV headers: expected `{}`, found `{}`",
                EXPECTED_HEADERS.join(","),
                found.join(", ")
            ),
            Self::InvalidRecord { location, message } => {
                write!(formatter, "invalid CSV: {location}: {message}")
            }
            Self::InvalidAmount { location, source } => {
                write!(formatter, "invalid CSV: {location}: {source}")
            }
            Self::InvalidUtf8 { location, source } => write!(
                formatter,
                "invalid CSV: {location}: fields must be valid UTF-8: {source}"
            ),
            Self::InvalidFieldCount { location, found } => write!(
                formatter,
                "invalid CSV: {location}: transaction rows must contain three or four fields, \
                 found {found}"
            ),
        }
    }
}

impl Error for InputError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::InvalidAmount { source, .. } => Some(source),
            Self::InvalidUtf8 { source, .. } => Some(source),
            Self::InvalidHeaders { .. }
            | Self::InvalidRecord { .. }
            | Self::InvalidFieldCount { .. } => None,
        }
    }
}

impl From<csv::Error> for InputError {
    fn from(error: csv::Error) -> Self {
        Self::Read(error)
    }
}

pub struct TransactionStream<R> {
    reader: Reader<R>,
    record: ByteRecord,
    finished: bool,
}

impl<R: Read> Iterator for TransactionStream<R> {
    type Item = Result<Transaction, InputError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }

        loop {
            match self.reader.read_byte_record(&mut self.record) {
                Ok(true) if is_whitespace_only(&self.record) => {}
                Ok(true) => {
                    let transaction = validate_field_count(&self.record)
                        .and_then(|()| parse_transaction(&self.record));
                    self.finished = transaction.is_err();
                    return Some(transaction);
                }
                Ok(false) => {
                    self.finished = true;
                    return None;
                }
                Err(error) => {
                    self.finished = true;
                    return Some(Err(error.into()));
                }
            }
        }
    }
}

/// Validates the CSV header and returns a lazy iterator over transaction rows.
///
/// # Errors
///
/// Returns [`InputError`] when the header cannot be read or does not exactly
/// match the required schema. Row errors are returned later by the iterator.
pub fn read_transactions<R: Read>(reader: R) -> Result<TransactionStream<R>, InputError> {
    let mut reader = ReaderBuilder::new()
        .buffer_capacity(CSV_BUFFER_CAPACITY)
        .flexible(true)
        .trim(Trim::Headers)
        .from_reader(reader);

    validate_headers(reader.byte_headers()?)?;

    Ok(TransactionStream {
        reader,
        record: ByteRecord::new(),
        finished: false,
    })
}

fn validate_field_count(record: &ByteRecord) -> Result<(), InputError> {
    if matches!(record.len(), 3 | 4) {
        Ok(())
    } else {
        Err(InputError::InvalidFieldCount {
            location: record_location(record),
            found: record.len(),
        })
    }
}

fn is_whitespace_only(record: &ByteRecord) -> bool {
    record.len() == 1
        && record
            .get(0)
            .is_some_and(|field| !field.is_empty() && field.iter().all(u8::is_ascii_whitespace))
}

fn invalid_record(record: &ByteRecord, message: impl Into<String>) -> InputError {
    InputError::InvalidRecord {
        location: record_location(record),
        message: message.into(),
    }
}

fn record_location(record: &ByteRecord) -> String {
    record.position().map_or_else(
        || "record at unknown position".to_owned(),
        |position| {
            format!(
                "record {} (line: {}, byte: {})",
                position.record(),
                position.line(),
                position.byte()
            )
        },
    )
}

fn validate_headers(headers: &ByteRecord) -> Result<(), InputError> {
    let valid = headers.len() == EXPECTED_HEADERS.len()
        && headers
            .iter()
            .zip(EXPECTED_HEADERS)
            .all(|(found, expected)| found == expected.as_bytes());

    if valid {
        Ok(())
    } else {
        Err(InputError::InvalidHeaders {
            found: reported_headers(headers),
        })
    }
}

fn reported_headers(headers: &ByteRecord) -> Vec<String> {
    let mut found: Vec<_> = headers
        .iter()
        .take(MAX_REPORTED_HEADERS)
        .map(|header| {
            let end = header.len().min(MAX_REPORTED_HEADER_BYTES);
            let mut displayed = String::new();
            for &byte in &header[..end] {
                displayed.extend(std::ascii::escape_default(byte).map(char::from));
            }
            if end < header.len() {
                displayed.push_str("...");
            }
            displayed
        })
        .collect();
    let omitted = headers.len().saturating_sub(MAX_REPORTED_HEADERS);
    if omitted > 0 {
        found.push(format!("<{omitted} additional headers>"));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failed"))
        }
    }

    struct HeaderThenFailingReader {
        header: Cursor<&'static [u8]>,
    }

    impl Read for HeaderThenFailingReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.header.position() < self.header.get_ref().len() as u64 {
                self.header.read(buffer)
            } else {
                Err(io::Error::other("row read failed"))
            }
        }
    }

    const SAMPLE: &str = "\
type, client, tx, amount
deposit, 1, 1, 1.0
deposit, 2, 2, 2.0
deposit, 1, 3, 2.0
withdrawal, 1, 4, 1.5
withdrawal, 2, 5, 3.0
";

    fn read_all(input: &str) -> Result<Vec<Transaction>, InputError> {
        read_transactions(input.as_bytes())?.collect()
    }

    #[test]
    fn reads_the_expected_csv_format_with_whitespace() {
        let transactions = read_all(SAMPLE).unwrap();

        assert_eq!(transactions.len(), 5);
        assert_eq!(transactions[0].kind(), TransactionType::Deposit);
        assert_eq!(transactions[0].client(), 1);
        assert_eq!(transactions[0].tx(), 1);
        assert_eq!(transactions[0].amount(), Some("1.0".parse().unwrap()));
        assert_eq!(transactions[0].status(), TransactionStatus::Pending);
        assert!(!transactions[0].is_accepted());
        assert_eq!(transactions[3].kind(), TransactionType::Withdrawal);
    }

    #[test]
    fn transaction_layout_remains_compact() {
        assert_eq!(std::mem::size_of::<Transaction>(), 32);
    }

    #[test]
    fn accepts_all_supported_types_and_integer_boundaries() {
        let input = "\
type,client,tx,amount
deposit,0,0,0
withdrawal,65535,4294967295,1.2345
dispute,1,1,0
resolve,2,2,0.0
chargeback,3,3,-0.0000
";

        let transactions = read_all(input).unwrap();

        assert_eq!(
            transactions
                .iter()
                .map(Transaction::kind)
                .collect::<Vec<_>>(),
            vec![
                TransactionType::Deposit,
                TransactionType::Withdrawal,
                TransactionType::Dispute,
                TransactionType::Resolve,
                TransactionType::Chargeback,
            ]
        );
        assert_eq!(transactions[1].client(), u16::MAX);
        assert_eq!(transactions[1].tx(), u32::MAX);
        assert_eq!(transactions[1].amount(), Some("1.2345".parse().unwrap()));
        assert_eq!(transactions[2].amount(), None);
        assert_eq!(transactions[3].amount(), None);
        assert_eq!(transactions[4].amount(), None);
    }

    #[test]
    fn accepts_lifecycle_amounts_that_are_empty_or_zero() {
        let input = "\
type,client,tx,amount
dispute,1,1,
resolve,2,2,0
chargeback,3,3,0.0000
dispute,4,4,+0
resolve,5,5,-0.0
";

        let transactions = read_all(input).unwrap();

        assert_eq!(transactions.len(), 5);
        assert!(
            transactions
                .iter()
                .all(|transaction| transaction.amount().is_none())
        );
    }

    #[test]
    fn accepts_common_csv_encodings_and_blank_lines() {
        let cases: [&[u8]; 6] = [
            b"type,client,tx,amount\r\ndeposit,1,1,1.0\r\n",
            b"\xef\xbb\xbftype,client,tx,amount\ndeposit,1,1,1.0\n",
            b"\"type\",\"client\",\"tx\",\"amount\"\n\" deposit \",\" 1 \",\" 1 \",\" 1.0 \"\n",
            b"type,client,tx,amount\n\ndeposit,1,1,1.0\n\n",
            b"type,client,tx,amount\n   \t\ndeposit,1,1,1.0\n",
            b"type,client,tx,amount\ndeposit,1,1,1.0",
        ];

        for input in cases {
            let transactions = read_transactions(input)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(transactions.len(), 1);
            assert_eq!(transactions[0].kind(), TransactionType::Deposit);
        }
    }

    #[test]
    fn rejects_headers_that_do_not_exactly_match_the_schema() {
        for input in [
            "",
            "client,type,tx,amount\n1,deposit,1,1.0\n",
            "type,client,amount\n deposit,1,1.0\n",
            "type,client,tx,amount,note\ndeposit,1,1,1.0,test\n",
            "kind,client,tx,amount\ndeposit,1,1,1.0\n",
            "Type,client,tx,amount\ndeposit,1,1,1.0\n",
            "type,client,client,amount\ndeposit,1,1,1.0\n",
            "type,client id,tx,amount\ndeposit,1,1,1.0\n",
        ] {
            assert!(matches!(
                read_transactions(input.as_bytes()),
                Err(InputError::InvalidHeaders { .. })
            ));
        }
    }

    #[test]
    fn rejects_invalid_column_values() {
        let cases = [
            "deposit,65536,1,1.0",
            "deposit,-1,1,1.0",
            "deposit,1.0,1,1.0",
            "deposit,letters,1,1.0",
            "deposit,,1,1.0",
            "deposit,1,4294967296,1.0",
            "deposit,1,-1,1.0",
            "deposit,1,1.0,1.0",
            "deposit,1,letters,1.0",
            "deposit,1,,1.0",
            "deposit,1,1,not-a-number",
            "deposit,1,1,1.23456",
            "deposit,1,1,NaN",
            "deposit,1,1,inf",
            "deposit,1,1,1e2",
            "deposit,1,1,.5",
            "deposit,1,1,1.",
            "deposit,1,1,1_000",
            "deposit,1,1,-1",
            "withdrawal,1,1,-0.0001",
            "deposit,1,1,17014118346046923173168730371588410.5728",
            "deposit,1,1,\"1,0\"",
        ];

        for row in cases {
            let input = format!("type,client,tx,amount\n{row}\n");
            assert!(read_all(&input).is_err());
        }
    }

    #[test]
    fn rejects_unknown_or_mis_cased_transaction_types() {
        for kind in ["", "other", "Deposit", "depositx", "dispute!"] {
            let input = format!("type,client,tx,amount\n{kind},1,1,1.0\n");
            let error = read_all(&input).unwrap_err();
            assert!(error.to_string().contains("type must be"));
        }
    }

    #[test]
    fn accepts_plus_signs_leading_zeroes_and_signed_zero() {
        let input = "\
type,client,tx,amount
deposit,+1,+01,+1
withdrawal,0002,0002,-0
deposit,3,3,0001.2300
";

        let transactions = read_all(input).unwrap();

        assert_eq!(transactions[0].client(), 1);
        assert_eq!(transactions[0].tx(), 1);
        assert_eq!(transactions[0].amount(), Some("1.0".parse().unwrap()));
        assert_eq!(transactions[1].amount(), Some(Amount::ZERO));
        assert_eq!(transactions[2].amount(), Some("1.23".parse().unwrap()));
    }

    #[test]
    fn enforces_type_specific_amount_presence() {
        let cases = [
            (
                "deposit,1,1,",
                "deposit and withdrawal transactions require an amount",
            ),
            (
                "withdrawal,1,1,",
                "deposit and withdrawal transactions require an amount",
            ),
            (
                "dispute,1,1,1.0",
                "dispute, resolve, and chargeback amount must be empty or zero",
            ),
            (
                "resolve,1,1,1.0",
                "dispute, resolve, and chargeback amount must be empty or zero",
            ),
            (
                "chargeback,1,1,1.0",
                "dispute, resolve, and chargeback amount must be empty or zero",
            ),
            (
                "chargeback,1,1,-1.0",
                "dispute, resolve, and chargeback amount must be empty or zero",
            ),
            ("dispute,1,1,zero", "expected a decimal number"),
            ("resolve,1,1,0.00000", "no more than 4 decimal places"),
        ];

        for (row, expected_error) in cases {
            let input = format!("type,client,tx,amount\n{row}\n");
            let error = read_all(&input).unwrap_err();
            assert!(
                error.to_string().contains(expected_error),
                "unexpected error: {error}"
            );
        }
    }

    #[test]
    fn rejects_rows_with_the_wrong_number_of_columns() {
        for row in [
            "deposit,1,1",
            "deposit,1,1,1.0,extra",
            "deposit,1,1,1.0,",
            "\"\"",
        ] {
            let input = format!("type,client,tx,amount\n{row}\n");
            assert!(read_all(&input).is_err(), "unexpectedly accepted `{row}`");
        }
    }

    #[test]
    fn accepts_lifecycle_rows_without_the_amount_column() {
        for kind in ["dispute", "resolve", "chargeback"] {
            let input = format!("type,client,tx,amount\n{kind},1,1\n");
            let transactions = read_all(&input).unwrap();
            assert_eq!(transactions.len(), 1);
            assert_eq!(transactions[0].amount(), None);
        }
    }

    #[test]
    fn deserializes_each_record_only_when_requested() {
        let input = "\
type,client,tx,amount
deposit,1,1,1.0
deposit,2,2,1.23456
";
        let mut transactions = read_transactions(input.as_bytes()).unwrap();

        let first = transactions.next().unwrap().unwrap();
        assert_eq!(first.client(), 1);
        assert_eq!(first.amount(), Some("1.0".parse().unwrap()));

        assert!(matches!(
            transactions.next().unwrap(),
            Err(InputError::InvalidAmount { .. })
        ));
        assert!(transactions.next().is_none());
    }

    #[test]
    fn input_errors_preserve_underlying_sources() {
        let header_error = read_transactions("wrong,header\n".as_bytes())
            .err()
            .unwrap();
        assert!(header_error.source().is_none());
        assert!(header_error.to_string().contains("invalid CSV headers"));

        let record_error = read_all("type,client,tx,amount\ndeposit,no,1,1.0\n").unwrap_err();
        assert!(record_error.source().is_none());
        assert!(record_error.to_string().contains("invalid CSV"));

        let amount_error = read_all("type,client,tx,amount\ndeposit,1,1,1.23456\n").unwrap_err();
        assert!(amount_error.source().is_some());

        let utf8_error = read_transactions(b"type,client,tx,amount\ndeposit,1,1,\xff\n".as_slice())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap_err();
        assert!(utf8_error.source().is_some());

        let reader_error = read_transactions(FailingReader).err().unwrap();
        assert!(reader_error.source().is_some());
    }

    #[test]
    fn reports_io_failures_while_reading_headers() {
        let error = read_transactions(FailingReader).err().unwrap();

        assert!(matches!(error, InputError::Read(_)));
        assert!(error.to_string().starts_with("input read failed:"));
        assert!(error.to_string().contains("read failed"));
    }

    #[test]
    fn reports_io_failures_while_reading_rows() {
        let reader = HeaderThenFailingReader {
            header: Cursor::new(b"type,client,tx,amount\n"),
        };
        let error = read_transactions(reader)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap_err();

        assert!(matches!(error, InputError::Read(_)));
        assert!(error.to_string().starts_with("input read failed:"));
        assert!(error.to_string().contains("row read failed"));
    }

    #[test]
    fn rejects_invalid_utf8_and_malformed_quoted_records() {
        let invalid_utf8 = b"type,client,tx,amount\ndeposit,1,1,\xff\n";
        assert!(matches!(
            read_transactions(invalid_utf8.as_slice())
                .unwrap()
                .collect::<Result<Vec<_>, _>>(),
            Err(InputError::InvalidUtf8 { .. })
        ));

        let malformed = "type,client,tx,amount\n\"deposit,1,1,1.0\n";
        assert!(read_all(malformed).is_err());
    }

    #[test]
    fn field_count_errors_include_the_record_position() {
        let error = read_all("type,client,tx,amount\ndeposit,1,1,1.0,extra\n").unwrap_err();
        let message = error.to_string();

        assert!(message.contains("record 1"));
        assert!(message.contains("line: 2"));
        assert!(message.contains("byte: 22"));
        assert!(message.contains("found 5"));
    }

    #[test]
    fn field_count_errors_handle_records_without_positions() {
        let error = validate_field_count(&ByteRecord::from(vec!["only"])).unwrap_err();

        assert!(error.to_string().contains("record at unknown position"));
    }

    #[test]
    fn invalid_header_diagnostics_are_bounded() {
        let oversized = "x".repeat(MAX_REPORTED_HEADER_BYTES * 2);
        let input = format!("{oversized},a,b,c,d,e,f,g,h,i\n");
        let error = read_transactions(input.as_bytes()).err().unwrap();
        let message = error.to_string();

        assert!(message.contains("..."));
        assert!(message.contains("<2 additional headers>"));
        assert!(message.len() < 256);
    }

    #[test]
    fn invalid_header_diagnostics_escape_non_ascii_and_control_bytes() {
        let error = read_transactions(b"type,\xc2\xa0client,tx,amount\n".as_slice())
            .err()
            .unwrap();

        assert!(error.to_string().contains(r"\xc2\xa0client"));
    }
}
