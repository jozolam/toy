use crate::{Account, Amount};
use csv::WriterBuilder;
use std::fmt::{self, Write as _};
use std::io::{self, Write};

const HEADERS: [&str; 5] = ["client", "available", "held", "total", "locked"];
const MAX_FIELD_BYTES: usize = 64;

#[derive(Debug)]
struct FieldBuffer {
    bytes: [u8; MAX_FIELD_BYTES],
    len: usize,
}

impl FieldBuffer {
    fn new() -> Self {
        Self {
            bytes: [0; MAX_FIELD_BYTES],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl fmt::Write for FieldBuffer {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        if value.len() > self.bytes.len() - self.len {
            return Err(fmt::Error);
        }

        let end = self.len + value.len();
        self.bytes[self.len..end].copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Writes final account state as deterministic compact CSV.
///
/// # Errors
///
/// Returns a CSV error when a row cannot be serialized or the output cannot be
/// written or flushed.
pub fn write_accounts<'a, W, I>(writer: &mut W, accounts: I) -> csv::Result<()>
where
    W: Write,
    I: IntoIterator<Item = &'a Account>,
{
    let mut accounts: Vec<_> = accounts.into_iter().collect();
    accounts.sort_unstable_by_key(|account| account.client());

    let mut writer = WriterBuilder::new().has_headers(false).from_writer(writer);
    writer.write_record(HEADERS)?;

    for account in accounts {
        let total = account_total(account)?;
        let client = format_field(account.client())?;
        let available = format_field(account.available())?;
        let held = format_field(account.held())?;
        let total = format_field(total)?;
        let locked = format_field(account.locked())?;
        writer.write_record([
            client.as_bytes(),
            available.as_bytes(),
            held.as_bytes(),
            total.as_bytes(),
            locked.as_bytes(),
        ])?;
    }

    writer.flush()?;
    Ok(())
}

fn format_field<T: fmt::Display>(value: T) -> csv::Result<FieldBuffer> {
    let mut field = FieldBuffer::new();
    write!(field, "{value}").map_err(|_| field_too_long_error())?;
    Ok(field)
}

fn field_too_long_error() -> csv::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("formatted output field exceeds {MAX_FIELD_BYTES} bytes"),
    )
    .into()
}

fn account_total(account: &Account) -> csv::Result<Amount> {
    account
        .total()
        .ok_or_else(|| io::Error::other("account total is out of range").into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PaymentEngine, read_transactions};
    use csv::Trim;
    use std::io;

    struct FailingWriter {
        bytes: Vec<u8>,
        fail_writes: bool,
    }

    impl Write for FailingWriter {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            if self.fail_writes {
                Err(io::Error::other("write failed"))
            } else {
                self.bytes.extend_from_slice(buffer);
                Ok(buffer.len())
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush failed"))
        }
    }

    #[test]
    fn writes_compact_csv_in_client_order() {
        let input = "\
type,client,tx,amount
deposit,2,1,2.0
deposit,1,2,1.5
";
        let mut engine = PaymentEngine::new();
        for transaction in read_transactions(input.as_bytes()).unwrap() {
            engine.process(transaction.unwrap()).unwrap();
        }
        let mut output = Vec::new();

        write_accounts(&mut output, engine.accounts()).unwrap();

        assert_eq!(
            String::from_utf8(output.clone()).unwrap(),
            "client,available,held,total,locked\n1,1.5,0.0,1.5,false\n2,2.0,0.0,2.0,false\n"
        );

        let mut reader = csv::ReaderBuilder::new()
            .trim(Trim::All)
            .from_reader(output.as_slice());
        assert_eq!(
            reader.headers().unwrap().iter().collect::<Vec<_>>(),
            HEADERS
        );
        assert_eq!(
            reader
                .records()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn writes_only_headers_when_there_are_no_accounts() {
        let engine = PaymentEngine::new();
        let mut output = Vec::new();

        write_accounts(&mut output, engine.accounts()).unwrap();

        assert_eq!(
            String::from_utf8(output).unwrap(),
            "client,available,held,total,locked\n"
        );
    }

    #[test]
    fn reports_output_flush_failures() {
        let engine = PaymentEngine::new();
        let mut output = FailingWriter {
            bytes: Vec::new(),
            fail_writes: false,
        };

        let error = write_accounts(&mut output, engine.accounts()).unwrap_err();

        assert!(error.to_string().contains("flush failed"));
    }

    #[test]
    fn reports_output_write_failures() {
        let mut engine = PaymentEngine::new();
        for client in 0..1_000_u16 {
            let input = format!("type,client,tx,amount\ndeposit,{client},{client},1.0\n");
            let transaction = read_transactions(input.as_bytes())
                .unwrap()
                .next()
                .unwrap()
                .unwrap();
            engine.process(transaction).unwrap();
        }
        let mut output = FailingWriter {
            bytes: Vec::new(),
            fail_writes: true,
        };

        let error = write_accounts(&mut output, engine.accounts()).unwrap_err();

        assert!(error.to_string().contains("write failed"));
    }

    #[test]
    fn rejects_values_larger_than_the_stack_field_buffer() {
        let oversized = "x".repeat(MAX_FIELD_BYTES + 1);

        let error = format_field(&oversized).unwrap_err();

        assert!(error.to_string().contains("formatted output field exceeds"));
    }
}
