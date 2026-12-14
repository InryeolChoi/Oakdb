//! Sessions: BEGIN, COMMIT and ROLLBACK (issue #35, design 0023).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use oakdb::fs::StdFs;
use oakdb::{CommitTicket, Db, DbHandle, TxnOn};

use crate::error::TransactionError;
use crate::executor;
use crate::parser::{self, Command};
use crate::{Output, SqlError};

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
}

impl<H: DbHandle> SessionOn<H> {
    /// A session on `db`, with no transaction open.
    pub fn new(db: H) -> Self {
        SessionOn { db, txn: None }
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
        match self.run(sql) {
            Ok(pending) => pending,
            Err(e) => Pending::done(Err(e)),
        }
    }

    fn run(&mut self, sql: &str) -> Result<Pending, SqlError> {
        Ok(match parser::parse_command(sql)? {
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
                Some(txn) => Pending::done(executor::apply(txn, statement)),
                None => {
                    let (output, ticket) = executor::start(self.db.clone(), statement)?;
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
