use crate::{Amount, Transaction, TransactionRejection, TransactionStatus, TransactionType};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    client: u16,
    available: Amount,
    held: Amount,
    locked: bool,
}

impl Account {
    fn new(client: u16) -> Self {
        Self {
            client,
            available: Amount::ZERO,
            held: Amount::ZERO,
            locked: false,
        }
    }

    #[must_use]
    pub fn client(&self) -> u16 {
        self.client
    }

    #[must_use]
    pub fn available(&self) -> Amount {
        self.available
    }

    #[must_use]
    pub fn held(&self) -> Amount {
        self.held
    }

    #[must_use = "account totals must be checked for representable overflow"]
    pub fn total(&self) -> Option<Amount> {
        self.available.checked_add(self.held)
    }

    #[must_use]
    pub fn locked(&self) -> bool {
        self.locked
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EngineError {
    client: u16,
    tx: u32,
    kind: EngineErrorKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineErrorKind {
    BalanceOutOfRange,
    TransactionAlreadyProcessed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinancialIdStatus {
    Unique,
    Duplicate,
}

impl FinancialIdStatus {
    pub(crate) fn classify(
        transaction: &Transaction,
        financial_transaction_ids: &mut HashSet<u32>,
    ) -> Self {
        if transaction.status() == TransactionStatus::Pending
            && transaction.is_financial()
            && !financial_transaction_ids.insert(transaction.tx())
        {
            Self::Duplicate
        } else {
            Self::Unique
        }
    }
}

impl EngineError {
    #[must_use]
    pub fn client(self) -> u16 {
        self.client
    }

    #[must_use]
    pub fn tx(self) -> u32 {
        self.tx
    }

    #[must_use]
    pub fn kind(self) -> EngineErrorKind {
        self.kind
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            EngineErrorKind::BalanceOutOfRange => write!(
                formatter,
                "balance is out of range for client {} while processing transaction {}",
                self.client, self.tx
            ),
            EngineErrorKind::TransactionAlreadyProcessed => write!(
                formatter,
                "transaction {} for client {} has already been processed",
                self.tx, self.client
            ),
        }
    }
}

impl Error for EngineError {}

#[derive(Debug, Default)]
struct ClientState {
    account: Option<Account>,
    transactions: Vec<Transaction>,
    originals: BTreeMap<u32, usize>,
}

#[derive(Clone, Copy)]
enum RequiredDisputeState {
    Clear,
    Active,
}

#[derive(Clone, Copy)]
enum LifecycleAction {
    Dispute,
    Resolve,
    Chargeback,
}

#[derive(Clone, Copy)]
struct OriginalMatch {
    history_index: usize,
    amount: Amount,
}

struct AccountTransition {
    available: Amount,
    held: Amount,
    locked: bool,
    disputed: bool,
}

impl ClientState {
    fn retain(&mut self, transaction: Transaction) {
        debug_assert!(!matches!(transaction.status(), TransactionStatus::Pending));
        let history_index = self.transactions.len();
        if transaction.is_disputable_original() {
            let previous = self.originals.insert(transaction.tx(), history_index);
            debug_assert!(previous.is_none());
        }
        self.transactions.push(transaction);
    }

    fn reject(&mut self, mut transaction: Transaction, rejection: TransactionRejection) {
        transaction.reject(rejection);
        self.retain(transaction);
    }

    fn require_original(
        &self,
        tx: u32,
        required_state: RequiredDisputeState,
    ) -> Result<OriginalMatch, TransactionRejection> {
        let history_index = self
            .originals
            .get(&tx)
            .copied()
            .ok_or(TransactionRejection::NoDisputableOriginal)?;
        let original = &self.transactions[history_index];
        let rejection = match (required_state, original.is_disputed()) {
            (RequiredDisputeState::Clear, true) => Some(TransactionRejection::AlreadyDisputed),
            (RequiredDisputeState::Active, false) => Some(TransactionRejection::NotUnderDispute),
            (RequiredDisputeState::Clear, false) | (RequiredDisputeState::Active, true) => None,
        };
        if let Some(rejection) = rejection {
            return Err(rejection);
        }

        Ok(OriginalMatch {
            history_index,
            amount: original.financial_amount(),
        })
    }
}

#[derive(Debug, Default)]
pub struct PaymentEngine {
    clients: HashMap<u16, ClientState>,
    financial_transaction_ids: HashSet<u32>,
}

impl PaymentEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one validated transaction to account state.
    ///
    /// # Errors
    ///
    /// Returns [`EngineError`] when balance arithmetic exceeds the supported
    /// fixed-point range. The affected account remains unchanged. Dispute,
    /// resolve, and chargeback events with no earlier accepted same-client
    /// deposit for the referenced transaction ID are marked rejected. A repeated
    /// dispute for an already disputed transaction is also rejected. Deposit and
    /// withdrawal IDs are global across all clients in this engine. Their first
    /// syntactically valid occurrence reserves the ID even when later rejected
    /// for insufficient funds or account lock, or when processing returns an
    /// arithmetic error. Repeated financial IDs are retained as duplicates and
    /// do not change balances.
    /// Once an account is locked by a chargeback, all later transactions are
    /// retained with an account-locked rejection.
    pub fn process(&mut self, transaction: Transaction) -> Result<(), EngineError> {
        let financial_id_status =
            FinancialIdStatus::classify(&transaction, &mut self.financial_transaction_ids);
        self.process_checked(transaction, financial_id_status)
    }

    /// Processes a transaction whose global financial ID was checked by the
    /// single-threaded parallel dispatcher. This deliberately leaves the
    /// shard-local ID set empty; do not mix this method with [`Self::process`]
    /// on the same engine.
    pub(crate) fn process_globally_validated(
        &mut self,
        transaction: Transaction,
        financial_id_status: FinancialIdStatus,
    ) -> Result<(), EngineError> {
        debug_assert!(self.financial_transaction_ids.is_empty());
        debug_assert!(
            financial_id_status == FinancialIdStatus::Unique || transaction.is_financial()
        );
        self.process_checked(transaction, financial_id_status)
    }

    fn process_checked(
        &mut self,
        transaction: Transaction,
        financial_id_status: FinancialIdStatus,
    ) -> Result<(), EngineError> {
        if transaction.status() != TransactionStatus::Pending {
            return Err(EngineError {
                client: transaction.client(),
                tx: transaction.tx(),
                kind: EngineErrorKind::TransactionAlreadyProcessed,
            });
        }
        let client_id = transaction.client();
        let client = self.clients.entry(client_id).or_default();

        if financial_id_status == FinancialIdStatus::Duplicate {
            client.reject(transaction, TransactionRejection::DuplicateTransactionId);
            return Ok(());
        }
        if client
            .account
            .as_ref()
            .is_some_and(|account| account.locked)
        {
            client.reject(transaction, TransactionRejection::AccountLocked);
            return Ok(());
        }

        match transaction.kind() {
            TransactionType::Deposit => Self::deposit(client, transaction),
            TransactionType::Withdrawal => Self::withdraw(client, transaction),
            TransactionType::Dispute => {
                Self::lifecycle(client, transaction, LifecycleAction::Dispute)
            }
            TransactionType::Resolve => {
                Self::lifecycle(client, transaction, LifecycleAction::Resolve)
            }
            TransactionType::Chargeback => {
                Self::lifecycle(client, transaction, LifecycleAction::Chargeback)
            }
        }
    }

    fn deposit(client: &mut ClientState, mut transaction: Transaction) -> Result<(), EngineError> {
        let amount = transaction.financial_amount();
        let client_id = transaction.client();
        let error = transaction_error(&transaction);
        let account = activate(&mut client.account, client_id);
        let available = account.available.checked_add(amount).ok_or(error)?;
        ensure_total_representable(available, account.held, error)?;
        account.available = available;
        transaction.accept();
        client.retain(transaction);
        Ok(())
    }

    fn withdraw(client: &mut ClientState, mut transaction: Transaction) -> Result<(), EngineError> {
        let amount = transaction.financial_amount();
        let client_id = transaction.client();
        let error = transaction_error(&transaction);
        let account = activate(&mut client.account, client_id);

        if account.available >= amount {
            let available = account.available.checked_sub(amount).ok_or(error)?;
            ensure_total_representable(available, account.held, error)?;
            account.available = available;
            transaction.accept();
        } else {
            client.reject(transaction, TransactionRejection::InsufficientFunds);
            return Ok(());
        }

        client.retain(transaction);
        Ok(())
    }

    fn lifecycle(
        client: &mut ClientState,
        mut transaction: Transaction,
        action: LifecycleAction,
    ) -> Result<(), EngineError> {
        let client_id = transaction.client();
        let error = transaction_error(&transaction);
        let required_state = match action {
            LifecycleAction::Dispute => RequiredDisputeState::Clear,
            LifecycleAction::Resolve | LifecycleAction::Chargeback => RequiredDisputeState::Active,
        };
        let original = match client.require_original(transaction.tx(), required_state) {
            Ok(original) => original,
            Err(rejection) => {
                client.reject(transaction, rejection);
                return Ok(());
            }
        };
        let account = activate(&mut client.account, client_id);
        let transition = match action {
            LifecycleAction::Dispute => AccountTransition {
                available: account
                    .available
                    .checked_sub(original.amount)
                    .ok_or(error)?,
                held: account.held.checked_add(original.amount).ok_or(error)?,
                locked: account.locked,
                disputed: true,
            },
            LifecycleAction::Resolve => AccountTransition {
                available: account
                    .available
                    .checked_add(original.amount)
                    .ok_or(error)?,
                held: account.held.checked_sub(original.amount).ok_or(error)?,
                locked: account.locked,
                disputed: false,
            },
            LifecycleAction::Chargeback => {
                let held = account.held.checked_sub(original.amount).ok_or(error)?;
                ensure_total_representable(account.available, held, error)?;
                AccountTransition {
                    available: account.available,
                    held,
                    locked: true,
                    disputed: false,
                }
            }
        };
        account.available = transition.available;
        account.held = transition.held;
        account.locked = transition.locked;
        client.transactions[original.history_index].set_disputed(transition.disputed);
        transaction.accept();
        client.retain(transaction);

        Ok(())
    }

    #[must_use]
    pub fn account(&self, client: u16) -> Option<&Account> {
        self.clients
            .get(&client)
            .and_then(|client| client.account.as_ref())
    }

    pub fn accounts(&self) -> impl Iterator<Item = &Account> {
        self.clients
            .values()
            .filter_map(|client| client.account.as_ref())
    }

    /// Returns every validated transaction for one client in input order,
    /// including rejected domain events.
    #[must_use]
    pub fn transactions_for(&self, client: u16) -> Option<&[Transaction]> {
        self.clients
            .get(&client)
            .map(|client| client.transactions.as_slice())
    }
}

/// Returns the client's account, creating a zero-balance one on first
/// non-duplicate financial reference.
///
/// Dispute handling only reaches this function after finding an original
/// transaction, which can only exist once the account was already created.
fn activate(account: &mut Option<Account>, client: u16) -> &mut Account {
    account.get_or_insert_with(|| Account::new(client))
}

/// Rejects a transition whose resulting total funds cannot be represented, so
/// no account is left partially updated.
fn ensure_total_representable(
    available: Amount,
    held: Amount,
    error: EngineError,
) -> Result<(), EngineError> {
    if available.checked_add(held).is_some() {
        Ok(())
    } else {
        Err(error)
    }
}

fn transaction_error(transaction: &Transaction) -> EngineError {
    EngineError {
        client: transaction.client(),
        tx: transaction.tx(),
        kind: EngineErrorKind::BalanceOutOfRange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TransactionStatus, read_transactions};

    fn process(input: &str) -> PaymentEngine {
        let mut engine = PaymentEngine::new();
        for transaction in read_transactions(input.as_bytes()).unwrap() {
            engine.process(transaction.unwrap()).unwrap();
        }
        engine
    }

    fn transaction(row: &str) -> Transaction {
        let input = format!("type,client,tx,amount\n{row}\n");
        read_transactions(input.as_bytes())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
    }

    #[test]
    fn processes_the_example_balances_and_ignores_insufficient_withdrawals() {
        let input = "\
type,client,tx,amount
deposit,1,1,1.0
deposit,2,2,2.0
deposit,1,3,2.0
withdrawal,1,4,1.5
withdrawal,2,5,3.0
dispute,2,5,
";
        let engine = process(input);
        let client_one = engine.account(1).unwrap();
        let client_two = engine.account(2).unwrap();

        assert_eq!(client_one.available(), "1.5".parse().unwrap());
        assert_eq!(client_one.held(), Amount::ZERO);
        assert_eq!(client_one.total().unwrap(), "1.5".parse().unwrap());
        assert!(!client_one.locked());

        assert_eq!(client_two.available(), "2.0".parse().unwrap());
        assert_eq!(client_two.total().unwrap(), "2.0".parse().unwrap());
        assert_eq!(
            engine.transactions_for(2).unwrap()[1].status(),
            TransactionStatus::Rejected(TransactionRejection::InsufficientFunds)
        );
        assert_eq!(
            engine.transactions_for(2).unwrap()[2].status(),
            TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal)
        );
    }

    #[test]
    fn insufficient_withdrawal_preserves_available_held_and_total_funds() {
        let mut engine = PaymentEngine::new();
        engine.process(transaction("deposit,1,1,10.0")).unwrap();
        engine.process(transaction("deposit,1,2,5.0")).unwrap();
        engine.process(transaction("dispute,1,1,0")).unwrap();
        let account_before = engine.account(1).unwrap().clone();

        engine.process(transaction("withdrawal,1,3,7.0")).unwrap();

        let account_after = engine.account(1).unwrap();
        assert_eq!(account_after, &account_before);
        assert_eq!(account_after.available(), "5.0".parse().unwrap());
        assert_eq!(account_after.held(), "10.0".parse().unwrap());
        assert_eq!(account_after.total().unwrap(), "15.0".parse().unwrap());
        assert_eq!(
            engine.transactions_for(1).unwrap()[3].status(),
            TransactionStatus::Rejected(TransactionRejection::InsufficientFunds)
        );
    }

    #[test]
    fn chargeback_after_spending_a_deposit_can_make_total_negative() {
        let engine = process(
            "\
type,client,tx,amount
deposit,1,1,10.0
withdrawal,1,2,10.0
dispute,1,1
chargeback,1,1
",
        );
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), "-10.0".parse().unwrap());
        assert_eq!(account.held(), Amount::ZERO);
        assert_eq!(account.total().unwrap(), "-10.0".parse().unwrap());
        assert!(account.locked());
    }

    #[test]
    fn ignores_administrative_events_without_a_same_client_original_transaction() {
        let input = "\
type,client,tx,amount
deposit,1,1,1.0
dispute,2,1,
dispute,1,2,
resolve,1,2,
resolve,4,1,
resolve,1,1,
chargeback,1,1,
chargeback,1,2,
chargeback,3,3,
";
        let engine = process(input);

        assert_eq!(engine.accounts().count(), 1);
        assert_eq!(
            engine
                .transactions_for(1)
                .unwrap()
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
                TransactionStatus::Rejected(TransactionRejection::NotUnderDispute),
                TransactionStatus::Rejected(TransactionRejection::NotUnderDispute),
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
            ]
        );
        assert_eq!(
            engine.transactions_for(2).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal)
        );
        assert_eq!(
            engine.transactions_for(3).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal)
        );
        assert_eq!(
            engine.transactions_for(4).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal)
        );
    }

    #[test]
    fn disputes_apply_to_deposits_and_reject_withdrawals() {
        let input = "\
type,client,tx,amount
deposit,1,1,2.0
withdrawal,1,2,1.0
dispute,1,1,
resolve,1,1,
deposit,2,3,5.0
withdrawal,2,4,1.0
dispute,2,4,
chargeback,2,4,
";
        let engine = process(input);
        let client_one = engine.account(1).unwrap();
        let client_two = engine.account(2).unwrap();

        assert_eq!(client_one.available(), "1.0".parse().unwrap());
        assert_eq!(client_one.held(), Amount::ZERO);
        assert_eq!(client_one.total().unwrap(), "1.0".parse().unwrap());
        assert_eq!(client_two.available(), "4.0".parse().unwrap());
        assert_eq!(client_two.held(), Amount::ZERO);
        assert_eq!(client_two.total().unwrap(), "4.0".parse().unwrap());
        assert!(!client_two.locked());

        assert_eq!(
            engine
                .transactions_for(1)
                .unwrap()
                .iter()
                .map(Transaction::kind)
                .collect::<Vec<_>>(),
            vec![
                TransactionType::Deposit,
                TransactionType::Withdrawal,
                TransactionType::Dispute,
                TransactionType::Resolve,
            ]
        );
        assert_eq!(
            engine
                .transactions_for(2)
                .unwrap()
                .iter()
                .map(Transaction::kind)
                .collect::<Vec<_>>(),
            vec![
                TransactionType::Deposit,
                TransactionType::Withdrawal,
                TransactionType::Dispute,
                TransactionType::Chargeback,
            ]
        );
        assert_eq!(
            engine
                .transactions_for(2)
                .unwrap()
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
            ]
        );
    }

    #[test]
    fn ignores_repeated_disputes_for_the_same_original_transaction() {
        let input = "\
type,client,tx,amount
deposit,1,1,2.0
dispute,1,1,
dispute,1,1,
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.held(), "2.0".parse().unwrap());
        assert_eq!(account.total().unwrap(), "2.0".parse().unwrap());
        let transactions = engine.transactions_for(1).unwrap();
        assert_eq!(transactions.len(), 3);
        assert!(transactions[1].is_accepted());
        assert_eq!(
            transactions[2].status(),
            TransactionStatus::Rejected(TransactionRejection::AlreadyDisputed)
        );
    }

    #[test]
    fn resolve_and_chargeback_require_an_active_dispute() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1,
resolve,1,1,
resolve,1,1,
chargeback,1,1,
dispute,1,1,
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.held(), "5.0".parse().unwrap());
        assert_eq!(account.total().unwrap(), "5.0".parse().unwrap());
        assert!(!account.locked());
        let transactions = engine.transactions_for(1).unwrap();
        assert_eq!(
            transactions
                .iter()
                .map(Transaction::kind)
                .collect::<Vec<_>>(),
            vec![
                TransactionType::Deposit,
                TransactionType::Dispute,
                TransactionType::Resolve,
                TransactionType::Resolve,
                TransactionType::Chargeback,
                TransactionType::Dispute,
            ]
        );
        assert_eq!(
            transactions
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::NotUnderDispute),
                TransactionStatus::Rejected(TransactionRejection::NotUnderDispute),
                TransactionStatus::Accepted,
            ]
        );
    }

    #[test]
    fn chargeback_freezes_the_account_and_ignores_later_transactions() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1,
chargeback,1,1,
deposit,1,2,3.0
withdrawal,1,3,1.0
dispute,1,1,
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.held(), Amount::ZERO);
        assert_eq!(account.total().unwrap(), Amount::ZERO);
        assert!(account.locked());
        let transactions = engine.transactions_for(1).unwrap();
        assert_eq!(transactions.len(), 6);
        assert_eq!(
            transactions
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::AccountLocked),
                TransactionStatus::Rejected(TransactionRejection::AccountLocked),
                TransactionStatus::Rejected(TransactionRejection::AccountLocked),
            ]
        );
    }

    #[test]
    fn applies_a_transaction_before_requesting_the_next_record() {
        let input = "\
type,client,tx,amount
deposit,1,1,1.0
deposit,1,2,2.0
";
        let mut transactions = read_transactions(input.as_bytes()).unwrap();
        let mut engine = PaymentEngine::new();

        engine
            .process(transactions.next().unwrap().unwrap())
            .unwrap();
        assert_eq!(
            engine.account(1).unwrap().available(),
            "1.0".parse().unwrap()
        );

        engine
            .process(transactions.next().unwrap().unwrap())
            .unwrap();
        assert_eq!(
            engine.account(1).unwrap().available(),
            "3.0".parse().unwrap()
        );
    }

    #[test]
    fn rejects_a_transaction_that_has_already_been_processed() {
        let mut engine = PaymentEngine::new();
        engine.process(transaction("deposit,1,1,10.0")).unwrap();
        let accepted = engine.transactions_for(1).unwrap()[0].clone();

        let error = engine.process(accepted).unwrap_err();

        assert_eq!(
            error.to_string(),
            "transaction 1 for client 1 has already been processed"
        );
        assert_eq!(error.client(), 1);
        assert_eq!(error.tx(), 1);
        assert_eq!(error.kind(), EngineErrorKind::TransactionAlreadyProcessed);
        assert_eq!(
            engine.account(1).unwrap().available(),
            "10.0".parse().unwrap()
        );
        assert_eq!(engine.transactions_for(1).unwrap().len(), 1);
    }

    #[test]
    fn rejects_balance_overflow_without_mutating_the_account() {
        let maximum = "17014118346046923173168730371588410.5727".parse().unwrap();
        let deposit = transaction("deposit,1,1,17014118346046923173168730371588410.5727");
        let overflowing_deposit = transaction("deposit,1,2,0.0001");
        let mut engine = PaymentEngine::new();

        engine.process(deposit).unwrap();
        let error = engine.process(overflowing_deposit).unwrap_err();

        assert_eq!(
            error.to_string(),
            "balance is out of range for client 1 while processing transaction 2"
        );
        assert_eq!(engine.account(1).unwrap().available(), maximum);
        assert_eq!(engine.account(1).unwrap().total().unwrap(), maximum);
        assert_eq!(engine.transactions_for(1).unwrap().len(), 1);
    }

    #[test]
    fn rejects_a_deposit_whose_total_overflows_even_though_available_fits() {
        let maximum: Amount = "17014118346046923173168730371588410.5727".parse().unwrap();
        let mut engine = PaymentEngine::new();
        engine
            .process(transaction(
                "deposit,1,1,17014118346046923173168730371588410.5727",
            ))
            .unwrap();
        engine.process(transaction("dispute,1,1")).unwrap();

        let error = engine
            .process(transaction(
                "deposit,1,2,17014118346046923173168730371588410.5727",
            ))
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "balance is out of range for client 1 while processing transaction 2"
        );
        let account = engine.account(1).unwrap();
        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.held(), maximum);
        assert_eq!(account.total().unwrap(), maximum);
        assert_eq!(engine.transactions_for(1).unwrap().len(), 2);
    }

    #[test]
    fn returns_none_for_an_unknown_account() {
        assert!(PaymentEngine::new().account(42).is_none());
    }

    #[test]
    fn withdrawal_for_an_unknown_client_creates_a_zero_balance_account() {
        let withdrawal = transaction("withdrawal,42,1,1.0");
        let mut engine = PaymentEngine::new();

        engine.process(withdrawal).unwrap();

        let account = engine.account(42).unwrap();
        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.total().unwrap(), Amount::ZERO);
        assert_eq!(engine.transactions_for(42).unwrap().len(), 1);
    }

    #[test]
    fn stores_each_clients_transactions_in_input_order() {
        let input = "\
type,client,tx,amount
deposit,1,1,2.0
deposit,2,2,3.0
withdrawal,1,3,0.5
dispute,1,1,
resolve,1,1,
dispute,2,2,
chargeback,2,2,
";
        let engine = process(input);
        let client_one = engine.transactions_for(1).unwrap();
        let client_two = engine.transactions_for(2).unwrap();

        assert_eq!(client_one.len(), 4);
        assert_eq!(
            client_one.iter().map(Transaction::kind).collect::<Vec<_>>(),
            vec![
                TransactionType::Deposit,
                TransactionType::Withdrawal,
                TransactionType::Dispute,
                TransactionType::Resolve,
            ]
        );
        assert_eq!(
            client_one.iter().map(Transaction::tx).collect::<Vec<_>>(),
            vec![1, 3, 1, 1]
        );
        assert_eq!(client_two.len(), 3);
        assert_eq!(client_two[0].kind(), TransactionType::Deposit);
        assert_eq!(client_two[1].kind(), TransactionType::Dispute);
        assert_eq!(client_two[2].kind(), TransactionType::Chargeback);
        assert!(engine.transactions_for(3).is_none());
    }

    #[test]
    fn duplicate_deposit_is_rejected_and_first_original_remains_disputable() {
        let input = "\
type,client,tx,amount
deposit,1,1,2.0
deposit,1,1,3.0
dispute,1,1,
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(account.held(), "2.0".parse().unwrap());
        assert_eq!(account.total().unwrap(), "2.0".parse().unwrap());
        assert_eq!(
            engine
                .transactions_for(1)
                .unwrap()
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId),
                TransactionStatus::Accepted,
            ]
        );
    }

    #[test]
    fn duplicate_deposit_cannot_reuse_an_accepted_withdrawal_id() {
        let input = "\
type,client,tx,amount
deposit,1,1,100.0
withdrawal,1,2,10.0
deposit,1,2,20.0
dispute,1,2
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), "90.0".parse().unwrap());
        assert_eq!(account.held(), Amount::ZERO);
        assert_eq!(account.total().unwrap(), "90.0".parse().unwrap());
        assert_eq!(
            engine
                .transactions_for(1)
                .unwrap()
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Accepted,
                TransactionStatus::Accepted,
                TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId),
                TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal),
            ]
        );
    }

    #[test]
    fn duplicate_financial_transaction_ids_are_global_across_clients() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,1,7.0
";
        let engine = process(input);

        assert_eq!(
            engine.account(1).unwrap().available(),
            "5.0".parse().unwrap()
        );
        assert!(engine.account(2).is_none());
        assert_eq!(
            engine.transactions_for(2).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
    }

    #[test]
    fn failed_withdrawal_transaction_id_cannot_be_retried_as_a_deposit() {
        let input = "\
type,client,tx,amount
withdrawal,1,1,5.0
deposit,1,1,5.0
";
        let engine = process(input);
        let account = engine.account(1).unwrap();

        assert_eq!(account.available(), Amount::ZERO);
        assert_eq!(
            engine
                .transactions_for(1)
                .unwrap()
                .iter()
                .map(Transaction::status)
                .collect::<Vec<_>>(),
            vec![
                TransactionStatus::Rejected(TransactionRejection::InsufficientFunds),
                TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId),
            ]
        );
    }

    #[test]
    fn lifecycle_reference_does_not_reserve_a_financial_transaction_id() {
        let input = "\
type,client,tx,amount
dispute,1,5,
deposit,2,5,7.0
";
        let engine = process(input);

        assert_eq!(
            engine.transactions_for(1).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::NoDisputableOriginal)
        );
        assert_eq!(
            engine.transactions_for(2).unwrap()[0].status(),
            TransactionStatus::Accepted
        );
        assert_eq!(
            engine.account(2).unwrap().available(),
            "7.0".parse().unwrap()
        );
    }

    #[test]
    fn duplicate_rejection_takes_precedence_over_insufficient_funds() {
        let input = "\
type,client,tx,amount
deposit,2,2,1.0
deposit,1,9,5.0
withdrawal,2,9,2.0
";
        let engine = process(input);

        assert_eq!(
            engine.transactions_for(2).unwrap()[1].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
        assert_eq!(
            engine.account(2).unwrap().available(),
            "1.0".parse().unwrap()
        );
    }

    #[test]
    fn duplicate_rejection_takes_precedence_after_account_lock() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1
chargeback,1,1
deposit,1,1,5.0
";
        let engine = process(input);

        assert_eq!(
            engine.transactions_for(1).unwrap()[3].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
    }

    #[test]
    fn overflowing_financial_transaction_still_reserves_its_id() {
        let maximum: Amount = "17014118346046923173168730371588410.5727".parse().unwrap();
        let mut engine = PaymentEngine::new();
        engine
            .process(transaction(
                "deposit,1,1,17014118346046923173168730371588410.5727",
            ))
            .unwrap();

        assert!(engine.process(transaction("deposit,1,2,0.0001")).is_err());
        engine.process(transaction("withdrawal,1,2,0")).unwrap();

        assert_eq!(engine.account(1).unwrap().available(), maximum);
        assert_eq!(
            engine.transactions_for(1).unwrap()[1].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
    }

    #[test]
    fn locked_financial_transaction_still_reserves_its_id_globally() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
dispute,1,1
chargeback,1,1
deposit,1,2,1.0
deposit,2,2,7.0
";
        let engine = process(input);

        assert_eq!(
            engine.transactions_for(1).unwrap()[3].status(),
            TransactionStatus::Rejected(TransactionRejection::AccountLocked)
        );
        assert_eq!(
            engine.transactions_for(2).unwrap()[0].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
        assert!(engine.account(2).is_none());
    }

    #[test]
    fn cross_client_duplicate_rejection_takes_precedence_after_account_lock() {
        let input = "\
type,client,tx,amount
deposit,1,1,5.0
deposit,2,2,5.0
dispute,2,2
chargeback,2,2
deposit,2,1,7.0
";
        let engine = process(input);

        assert_eq!(
            engine.transactions_for(2).unwrap()[3].status(),
            TransactionStatus::Rejected(TransactionRejection::DuplicateTransactionId)
        );
    }
}
