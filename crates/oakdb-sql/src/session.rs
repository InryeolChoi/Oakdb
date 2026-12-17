//! Sessions: BEGIN, COMMIT and ROLLBACK (issue #35, design 0023).

use std::collections::HashMap;
use std::future::Future;
use std::ops::Bound;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use oakdb::fs::StdFs;
use oakdb::{CommitTicket, Db, DbHandle, TxnOn};

use crate::error::TransactionError;
use crate::parser::{self, Command, Statement};
use crate::{catalog, executor, planner};
use crate::{Output, RowSink, SqlError};

/// Runs SQL statements one after another, and keeps a transaction open
/// between them from BEGIN to COMMIT or ROLLBACK. Outside a transaction
/// each statement commits on its own (autocommit), as [`crate::execute`]
/// does. A server keeps one session per connection.
///
/// It borrows the database, so the borrow checker sees that it, and the
/// transaction in it, end before the database does (design 0023, T1). An
/// [`OwnedSession`] holds an `Arc` of the database instead, so an async
/// server's task can keep it across `.await` (issue #66, design 0030 Q2).
///
/// [`SessionOn::execute`] waits for a commit's sync; [`SessionOn::start`]
/// returns before it, with a [`Pending`] answer to wait for or await, so
/// an async server's worker thread is not held meanwhile (design 0030 Q3).
///
/// Only COMMIT and ROLLBACK end a transaction (T6). A statement that fails
/// inside one is undone alone and the transaction stays open (T5). COMMIT
/// ends it even when it fails: on [`SqlError::TransactionConflict`]
/// nothing was written and the transaction has to run again from BEGIN. Dropping the
/// session rolls an open transaction back (T10).
///
/// ```
/// use oakdb::{fs::sim::SimFs, Db};
/// use oakdb_sql::{execute, Output, Session};
///
/// let db = Db::open_with(SimFs::new(), "/db").unwrap();
/// let mut session = Session::new(&db);
/// session.execute("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
/// session.execute("BEGIN").unwrap();
/// session.execute("INSERT INTO t VALUES (1)").unwrap();
/// // Not committed yet: a statement of its own does not see the row.
/// let out = execute(&db, "SELECT * FROM t").unwrap();
/// assert_eq!(out, Output::Rows { columns: vec!["id".into()], rows: vec![] });
/// session.execute("COMMIT").unwrap();
/// ```
pub type Session<'db, F = StdFs> = SessionOn<&'db Db<F>>;

/// A session that holds its database rather than borrowing it: see
/// [`Session`]. It is `'static` and `Send`, and the database is not
/// dropped while it lives.
pub type OwnedSession<F = StdFs> = SessionOn<Arc<Db<F>>>;

/// A session on a database held by `H`: see [`Session`] and
/// [`OwnedSession`].
pub struct SessionOn<H: DbHandle> {
    db: H,
    /// The transaction BEGIN opened, until COMMIT or ROLLBACK.
    txn: Option<TxnOn<H>>,
    /// The committed tables [`SessionOn::touches_one_key`] planned on, by
    /// name. A committed table never changes (there is no ALTER or DROP),
    /// so it is read once instead of opening a transaction per statement
    /// (#115). Only a hint for where a statement runs: the statement itself
    /// reads the catalog again.
    tables: HashMap<String, Arc<catalog::Table>>,
}

impl<H: DbHandle> SessionOn<H> {
    /// A session on `db`, with no transaction open.
    pub fn new(db: H) -> Self {
        SessionOn {
            db,
            txn: None,
            tables: HashMap::new(),
        }
    }

    /// Runs one statement or transaction command, with an optional
    /// trailing semicolon. BEGIN, COMMIT and ROLLBACK return
    /// [`Output::Done`]; one that does not fit the session's state fails
    /// with [`SqlError::Transaction`] and leaves the open transaction, if
    /// any, as it was.
    pub fn execute(&mut self, sql: &str) -> Result<Output, SqlError> {
        self.start(sql).wait()
    }

    /// Runs `sql` as [`SessionOn::execute`] does, up to its commit: a
    /// COMMIT, or a statement outside a transaction that commits on its
    /// own, is sent to the commit thread and not waited for. The answer,
    /// the one `execute` would return, comes to the [`Pending`] returned.
    ///
    /// The session's state changes before this returns: after a COMMIT it
    /// is out of the transaction, whatever the answer. Dropping the
    /// [`Pending`] does not take the commit back.
    pub fn start(&mut self, sql: &str) -> Pending {
        match self.prepare(sql) {
            Ok(prepared) => self.start_prepared(prepared),
            Err(e) => Pending::done(Err(e)),
        }
    }

    /// Parses `sql` without running it, so the caller can look at it with
    /// [`SessionOn::touches_one_key`] and then run it, on this thread or
    /// another, with [`SessionOn::start_prepared`] (issue #108).
    pub fn prepare(&self, sql: &str) -> Result<Prepared, SqlError> {
        Ok(Prepared(parser::parse_command(sql)?))
    }

    /// Runs a statement [`SessionOn::prepare`] parsed, as
    /// [`SessionOn::start`] runs its text.
    pub fn start_prepared(&mut self, prepared: Prepared) -> Pending {
        match self.run(prepared.0, None) {
            Ok(pending) => pending,
            Err(e) => Pending::done(Err(e)),
        }
    }

    /// Runs `prepared` as [`SessionOn::start_prepared`] does, except that
    /// a SELECT hands its column names and rows to `sink` as it reads
    /// them, instead of collecting them: its answer is `Output::Rows` with
    /// no columns and no rows (issue #109, design 0036 Q1 D). Any other
    /// statement leaves `sink` alone and answers as before.
    ///
    /// The answer still decides: on an error, what the sink got is to be
    /// thrown away. A SELECT on its own ends with the same check a commit
    /// makes, so a stopped engine fails it after its rows were sent to the
    /// sink.
    pub fn start_prepared_into(&mut self, prepared: Prepared, sink: &mut dyn RowSink) -> Pending {
        match self.run(prepared.0, Some(sink)) {
            Ok(pending) => pending,
            Err(e) => Pending::done(Err(e)),
        }
    }

    /// Whether `prepared` reads or writes one key of a table at most, told
    /// from its plan before it runs (issue #108, design 0034 Q2): a
    /// SELECT, UPDATE or DELETE whose WHERE pins the primary key to one
    /// value, an INSERT, CREATE TABLE or a transaction command. A SELECT,
    /// UPDATE or DELETE that may go over a range of rows, or all of them,
    /// does not. The async server runs the first kind on its worker and
    /// the rest on a thread of their own.
    ///
    /// Only the table and the WHERE are looked at. A statement whose table
    /// or WHERE fails (no such table, no such column in WHERE) counts as
    /// touching one key: it fails at once. One that fails elsewhere, on a
    /// column of the SELECT list or of SET, is told by its WHERE as if it
    /// did not fail; it fails just the same where it runs (#115).
    ///
    /// Inside a transaction the plan reads that transaction's catalog.
    /// Outside one it reads the tables committed, which the session keeps
    /// once read rather than opening a transaction each time (#115).
    pub fn touches_one_key(&mut self, prepared: &Prepared) -> bool {
        let Command::Run(statement) = &prepared.0 else {
            return true;
        };
        // No wildcard here on purpose: a statement kind that changes a
        // table once it exists (ALTER, DROP) must come through this match
        // (#115). Forgetting the table in this session's `self.tables` is
        // then not enough: every other session keeps its own copy. Such a
        // statement must make every session's copies go, for instance with
        // a catalog generation number in the engine that it bumps, and
        // that a session compares before trusting `self.tables` (#117 Q1).
        let (name, filter) = match statement {
            Statement::Select { table, filter, .. }
            | Statement::Update { table, filter, .. }
            | Statement::Delete { table, filter } => (table, filter),
            Statement::CreateTable { .. } | Statement::Insert { .. } => return true,
        };
        let Some(table) = self.table(name) else {
            return true;
        };
        let Some(filter) = filter else {
            return false;
        };
        match planner::plan(&table, Some(filter.clone())) {
            Ok(plan) => matches!(
                &plan.range,
                (Bound::Included(from), Bound::Included(to)) if from == to
            ),
            Err(_) => true,
        }
    }

    /// The table named `name` as this session sees it now, or `None` if
    /// there is none: from the open transaction, or else from the tables
    /// kept, reading a committed one the first time.
    fn table(&mut self, name: &str) -> Option<Arc<catalog::Table>> {
        if let Some(txn) = &self.txn {
            return catalog::get(txn, name).ok().map(Arc::new);
        }
        if let Some(table) = self.tables.get(name) {
            return Some(Arc::clone(table));
        }
        let table = Arc::new(catalog::get(&TxnOn::begin(self.db.clone()), name).ok()?);
        self.tables.insert(name.to_owned(), Arc::clone(&table));
        Some(table)
    }

    fn run(
        &mut self,
        command: Command,
        sink: Option<&mut dyn RowSink>,
    ) -> Result<Pending, SqlError> {
        Ok(match command {
            Command::Begin => {
                if self.txn.is_some() {
                    return Err(SqlError::Transaction(TransactionError::AlreadyBegun));
                }
                // A stopped engine can commit nothing, so BEGIN says so
                // at once, as every statement after it would (design 0023,
                // section 5).
                self.db.db().check_running()?;
                // The transaction reads the database as committed now
                // (T7).
                self.txn = Some(TxnOn::begin(self.db.clone()));
                Pending::done(Ok(Output::Done))
            }
            Command::Commit => {
                let txn = self.take_open()?;
                Pending::committing(txn.submit(), Output::Done, Ends::Transaction)
            }
            Command::Rollback => {
                self.take_open()?.rollback();
                Pending::done(Ok(Output::Done))
            }
            Command::Run(statement) => match &mut self.txn {
                Some(txn) => Pending::done(executor::apply_into(txn, statement, sink)),
                None => {
                    let (output, ticket) = executor::start(self.db.clone(), statement, sink)?;
                    Pending::committing(ticket, output, Ends::Statement)
                }
            },
        })
    }

    /// Whether a transaction is open: BEGIN ran, and COMMIT or ROLLBACK
    /// has not yet.
    pub fn in_transaction(&self) -> bool {
        self.txn.is_some()
    }

    /// Takes the open transaction out of the session, which ends it there
    /// whatever becomes of it.
    fn take_open(&mut self) -> Result<TxnOn<H>, SqlError> {
        self.txn
            .take()
            .ok_or(SqlError::Transaction(TransactionError::NotBegun))
    }
}

impl<H: DbHandle> std::fmt::Debug for SessionOn<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("in_transaction", &self.in_transaction())
            .finish_non_exhaustive()
    }
}

/// What a commit that fails rolls back: how its conflict is reported.
#[derive(Debug, Clone, Copy)]
enum Ends {
    /// COMMIT: the whole transaction, from BEGIN, has to run again (design
    /// 0023, 5-2): [`SqlError::TransactionConflict`].
    Transaction,
    /// A statement that ran on its own: [`SqlError::Engine`].
    Statement,
}

/// A statement or transaction command parsed and not yet run: see
/// [`SessionOn::prepare`].
#[derive(Debug)]
pub struct Prepared(Command);

/// The answer to a statement from [`SessionOn::start`], which may still
/// be waiting for its commit: [`Pending::wait`] for it, or `.await` it.
/// The engine's [`CommitTicket`] is what it waits on; no async runtime is
/// needed.
#[must_use = "a dropped answer's commit goes on, but its answer is lost"]
#[derive(Debug)]
pub struct Pending {
    state: Option<PendingState>,
}

#[derive(Debug)]
enum PendingState {
    Done(Result<Output, SqlError>),
    Committing {
        ticket: CommitTicket,
        output: Output,
        ends: Ends,
    },
}

impl Pending {
    fn done(result: Result<Output, SqlError>) -> Self {
        Pending {
            state: Some(PendingState::Done(result)),
        }
    }

    fn committing(ticket: CommitTicket, output: Output, ends: Ends) -> Self {
        if ticket.is_ready() {
            // A SELECT on its own: nothing went to the commit thread.
            return Pending::done(finish(ticket.wait(), output, ends));
        }
        Pending {
            state: Some(PendingState::Committing {
                ticket,
                output,
                ends,
            }),
        }
    }

    /// Whether the answer is known without waiting: nothing was sent to
    /// the commit thread.
    pub fn is_done(&self) -> bool {
        matches!(self.state, Some(PendingState::Done(_)))
    }

    /// Waits for the answer, parking this thread.
    pub fn wait(mut self) -> Result<Output, SqlError> {
        match self.state.take().expect("an answer is taken once") {
            PendingState::Done(result) => result,
            PendingState::Committing {
                ticket,
                output,
                ends,
            } => finish(ticket.wait(), output, ends),
        }
    }
}

impl Future for Pending {
    type Output = Result<Output, SqlError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let committed = match self.state.as_mut().expect("an answer is taken once") {
            PendingState::Done(_) => None,
            PendingState::Committing { ticket, .. } => match Pin::new(ticket).poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(result) => Some(result),
            },
        };
        Poll::Ready(match (self.state.take(), committed) {
            (Some(PendingState::Done(result)), _) => result,
            (Some(PendingState::Committing { output, ends, .. }), Some(result)) => {
                finish(result, output, ends)
            }
            _ => unreachable!("a commit's answer is polled only while committing"),
        })
    }
}

/// The statement's answer, once its commit answered `committed`.
fn finish(committed: oakdb::Result<()>, output: Output, ends: Ends) -> Result<Output, SqlError> {
    match committed {
        Ok(()) => Ok(output),
        Err(e @ oakdb::Error::Conflict { .. }) => Err(match ends {
            Ends::Transaction => SqlError::TransactionConflict(e),
            Ends::Statement => SqlError::Engine(e),
        }),
        Err(e) => Err(SqlError::Engine(e)),
    }
}
