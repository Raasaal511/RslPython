//! Postgres client: a pool, queries, and transactions.

mod codec;
mod pool;

use std::cell::{Cell, RefCell};
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use tokio_postgres::Row;

use crate::builtins::{given, integer, natives, option, text};
use crate::dict::Dict;
use crate::error::{Result, raise, type_error, value_error};
use crate::http::{Finished, Pending, database, this_database};
use crate::interp::Vm;
use crate::shape;
use crate::value::{BuiltinType, Native, Value};

pub use pool::Pool;
use pool::{Lease, Outcome, failed, runtime};

const DEFAULT_SIZE: i64 = 10;
const DEFAULT_TIMEOUT_SECS: i64 = 30;

/// Functions of the `postgres` module.
pub static FUNCTIONS: &[Native] = natives! {
    "Pool"("url", "size", "timeout") 1 |_, args| {
        let url = text(&args[0], "Pool() URL")?;
        let size = positive(args, 1, "Pool() size", DEFAULT_SIZE)?;
        let seconds = positive(args, 2, "Pool() timeout", DEFAULT_TIMEOUT_SECS)?;
        // Larger values make no sense, and the semaphore has a limit.
        let pool = Pool::new(&url, size.min(10_000) as usize, Duration::from_secs(seconds))?;
        Ok(database(Object::Pool(Arc::new(pool))))
    };
};

static POOL: &[Native] = natives! {
    "close"("self") 1 |_, args| {
        if let Object::Pool(pool) = this_database(args)? {
            pool.close();
        }
        Ok(Value::None)
    };
    "execute"("self", "sql", "args") 2 execute;
    "execute_many"("self", "sql", "rows") 3 execute_many;
    "one"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::One);
    "query"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::All);
    "transaction"("self", "isolation") 1 transaction;
    "value"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::Value);
};

static TRANSACTION: &[Native] = natives! {
    "__aenter__"("self") 1 |vm, args| start(vm, args, Action::Enter);
    "__aexit__"("self", "kind", "value", "trace") 4 |vm, args| {
        start(vm, args, Action::Exit(matches!(args[2], Value::None)))
    };
    "__enter__"("self") 1 |vm, args| {
        if vm.in_async {
            return Err(type_error("use `async with` for a transaction inside `async def`"));
        }
        start(vm, args, Action::Enter)
    };
    "__exit__"("self", "kind", "value", "trace") 4 |vm, args| {
        start(vm, args, Action::Exit(matches!(args[2], Value::None)))
    };
    "execute"("self", "sql", "args") 2 execute;
    "execute_many"("self", "sql", "rows") 3 execute_many;
    "one"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::One);
    "query"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::All);
    "transaction"("self") 1 transaction;
    "value"("self", "sql", "args", "type") 2 |vm, args| query(vm, args, Form::Value);
};

/// Object of this module.
#[derive(Clone, Debug)]
pub enum Object {
    /// Connections to a database.
    Pool(Arc<Pool>),
    /// Transaction or a savepoint inside one.
    Transaction(Rc<Transaction>),
}

impl Object {
    /// Type name.
    pub const fn kind(&self) -> BuiltinType {
        match self {
            Self::Pool(_) => BuiltinType::Pool,
            Self::Transaction(_) => BuiltinType::Transaction,
        }
    }

    /// Methods.
    pub fn methods(&self) -> &'static [Native] {
        match self {
            Self::Pool(_) => POOL,
            Self::Transaction(_) => TRANSACTION,
        }
    }
}

/// `with db.transaction()`.
#[derive(Debug)]
pub struct Transaction {
    session: Rc<Session>,
    /// Number of transactions around this one. The outermost has 0, the others are savepoints.
    level: u32,
    begin: String,
    status: Cell<Status>,
}

/// What nested transactions share.
#[derive(Debug)]
struct Session {
    pool: Arc<Pool>,
    /// Taken out while a query runs.
    lease: RefCell<Option<Lease>>,
    /// A query failed, so the server ignores everything until a rollback.
    failed: Cell<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    New,
    Open,
    Over,
}

/// Work that needs the database.
#[derive(Debug)]
pub struct Call {
    object: Object,
    action: Action,
}

#[derive(Debug)]
enum Action {
    Query {
        sql: String,
        args: Vec<Value>,
        form: Form,
        kind: Option<Value>,
    },
    Execute(String, Option<Vec<Value>>),
    Many(String, Vec<Vec<Value>>),
    Enter,
    /// Commits when true.
    Exit(bool),
}

/// What a query returns.
#[derive(Clone, Copy, Debug)]
pub enum Form {
    All,
    One,
    Value,
}

/// Result of a call.
#[derive(Debug)]
pub enum Answer {
    Rows(Vec<Row>, Form, Option<Value>),
    Count(u64),
    Entered(Rc<Transaction>),
    Left,
}

// Methods ---------------------------------------------------------------------------------------

fn positive(args: &[Value], index: usize, what: &str, default: i64) -> Result<u64> {
    let value = option(args, index).map_or(Ok(default), |value| integer(value, what))?;
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| value_error(format!("{what} must be a positive int")))
}

fn start(vm: &mut Vm, args: &[Value], action: Action) -> Result {
    let object = this_database(args)?;
    vm.pending(Pending::Database(Box::new(Call { object, action })))
}

fn query(vm: &mut Vm, args: &[Value], form: Form) -> Result {
    let kind = given(args, 3).cloned();
    if let Some(kind) = &kind {
        // A wrong type must not surface after the query has changed something.
        shape::check(kind)?;
    }
    let action = Action::Query {
        sql: statement(args)?,
        args: option(args, 2).map_or_else(|| Ok(Vec::new()), arguments)?,
        form,
        kind,
    };
    start(vm, args, action)
}

fn execute(vm: &mut Vm, args: &[Value]) -> Result {
    let values = option(args, 2).map(arguments).transpose()?;
    start(vm, args, Action::Execute(statement(args)?, values))
}

fn execute_many(vm: &mut Vm, args: &[Value]) -> Result {
    let rows = vm
        .collect(&args[2])?
        .iter()
        .map(arguments)
        .collect::<Result<_>>()?;
    start(vm, args, Action::Many(statement(args)?, rows))
}

fn transaction(_: &mut Vm, args: &[Value]) -> Result {
    let transaction = match this_database(args)? {
        Object::Pool(pool) => {
            let begin = match option(args, 1) {
                None => "BEGIN".to_string(),
                Some(level) => {
                    let level = text(level, "isolation")?.to_ascii_uppercase();
                    if !matches!(
                        level.as_str(),
                        "READ COMMITTED" | "REPEATABLE READ" | "SERIALIZABLE"
                    ) {
                        return Err(value_error(
                            "isolation must be `read committed`, `repeatable read`, or \
                             `serializable`",
                        ));
                    }
                    format!("BEGIN ISOLATION LEVEL {level}")
                }
            };
            Transaction {
                session: Rc::new(Session {
                    pool,
                    lease: RefCell::new(None),
                    failed: Cell::new(false),
                }),
                level: 0,
                begin,
                status: Cell::new(Status::New),
            }
        }
        Object::Transaction(outer) => {
            let level = outer.level + 1;
            Transaction {
                session: Rc::clone(&outer.session),
                level,
                begin: format!("SAVEPOINT s{level}"),
                status: Cell::new(Status::New),
            }
        }
    };
    Ok(database(Object::Transaction(Rc::new(transaction))))
}

/// Reads the SQL text. `BEGIN` would leave a transaction open on a connection of the pool.
fn statement(args: &[Value]) -> Result<String> {
    let sql = text(&args[1], "SQL")?;
    let first = first_word(&sql);
    let is_control = matches!(
        first.as_str(),
        "begin" | "start" | "commit" | "end" | "rollback" | "abort" | "savepoint" | "release"
    );
    if is_control {
        let last = sql.trim_end_matches(|char: char| char == ';' || char.is_whitespace());
        let last = last
            .rsplit_once(';')
            .map_or_else(String::new, |(_, last)| first_word(last));
        let is_whole = matches!(first.as_str(), "begin" | "start")
            && matches!(last.as_str(), "commit" | "end" | "rollback");
        if !is_whole || matches!(this_database(args)?, Object::Transaction(_)) {
            return Err(raise(
                "PostgresError",
                format!(
                    "use `with db.transaction()` instead of `{}`",
                    first.to_ascii_uppercase()
                ),
            ));
        }
    }
    Ok(sql.to_string())
}

fn first_word(sql: &str) -> String {
    sql.trim_start()
        .split(|char: char| !char.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn arguments(value: &Value) -> Result<Vec<Value>> {
    match value {
        Value::List(items) => Ok(items.borrow().clone()),
        Value::Tuple(items) => Ok(items.to_vec()),
        other => Err(type_error(format!(
            "the arguments of a query must be a list such as `[user_id]`, found `{}`",
            other.type_name()
        ))),
    }
}

// Running ---------------------------------------------------------------------------------------

impl Call {
    /// Does the work without blocking the thread.
    pub async fn run(self) -> Outcome<Finished> {
        let answer = match &self.object {
            Object::Pool(pool) => {
                let mut lease = pool.acquire().await?;
                if let Action::Many(sql, rows) = &self.action {
                    // All rows or none.
                    lease.begin("BEGIN").await?;
                    let total = lease.many(sql, rows).await;
                    if !lease.is_broken() {
                        let ended = lease.end(total.is_ok()).await;
                        if total.is_ok() {
                            ended?;
                        }
                    }
                    total.map(Answer::Count)
                } else {
                    self.action.perform(&mut lease).await
                }
            }
            Object::Transaction(transaction) => match self.action {
                Action::Enter => transaction.enter().await,
                Action::Exit(commit) => transaction.exit(commit).await,
                action => transaction.perform(&action).await,
            },
        };
        answer.map(Finished::Database)
    }

    /// Does the work and blocks the thread.
    pub fn finish(self) -> Outcome<Finished> {
        // Gives timers a place to run. The connections have threads of their own.
        let _guard = runtime()?.enter();
        // The budget of a surrounding task would never be refilled while this blocks.
        let mut work = pin!(tokio::task::unconstrained(self.run()));
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut context = Context::from_waker(&waker);
        loop {
            match work.as_mut().poll(&mut context) {
                Poll::Ready(finished) => return finished,
                Poll::Pending => thread::park(),
            }
        }
    }
}

/// Continues a thread that waits in `Call::finish`.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

impl Action {
    async fn perform(&self, lease: &mut Lease) -> Outcome<Answer> {
        match self {
            Self::Query {
                sql,
                args,
                form,
                kind,
            } => {
                let (rows, _) = lease.query(sql, args).await?;
                Ok(Answer::Rows(rows, *form, kind.clone()))
            }
            Self::Execute(sql, Some(args)) => {
                let (_, count) = lease.query(sql, args).await?;
                Ok(Answer::Count(count))
            }
            Self::Execute(sql, None) => lease.script(sql).await.map(Answer::Count),
            Self::Many(sql, rows) => lease.many(sql, rows).await.map(Answer::Count),
            Self::Enter | Self::Exit(_) => Ok(Answer::Left),
        }
    }
}

impl Session {
    /// Runs work on the connection of the transaction.
    async fn with<T>(&self, work: impl AsyncFnOnce(&mut Lease) -> Outcome<T>) -> Outcome<T> {
        let lease = self.lease.borrow_mut().take();
        let mut lease =
            lease.ok_or_else(|| failed("the connection of this transaction is closed or busy"))?;
        let finished = work(&mut lease).await;
        // Dropping a broken connection makes the server undo the transaction.
        if !lease.is_broken() {
            *self.lease.borrow_mut() = Some(lease);
        }
        finished
    }
}

impl Transaction {
    async fn perform(&self, action: &Action) -> Outcome<Answer> {
        match self.status.get() {
            Status::New => return Err(failed("enter the transaction with `with` first")),
            Status::Over => return Err(failed("the transaction is over")),
            Status::Open => {}
        }
        let session = &self.session;
        let answer = session
            .with(async |lease| action.perform(lease).await)
            .await;
        if let Err(failure) = &answer
            && failure.kind == "PostgresError"
        {
            session.failed.set(true);
        }
        answer
    }

    async fn enter(self: &Rc<Self>) -> Outcome<Answer> {
        if self.status.get() != Status::New {
            return Err(failed("a transaction can be entered only once"));
        }
        if self.level == 0 {
            let mut lease = self.session.pool.acquire().await?;
            lease.begin(&self.begin).await?;
            *self.session.lease.borrow_mut() = Some(lease);
        } else {
            self.session
                .with(async |lease| lease.script(&self.begin).await)
                .await?;
        }
        self.status.set(Status::Open);
        Ok(Answer::Entered(Rc::clone(self)))
    }

    async fn exit(&self, commit: bool) -> Outcome<Answer> {
        let session = &self.session;
        self.status.set(Status::Over);
        // `COMMIT` after a failed query silently becomes a rollback, so it must be an error.
        let has_failed = session.failed.replace(false);
        let saves = commit && !has_failed;
        let ended = if self.level == 0 {
            let ended = session.with(async |lease| lease.end(saves).await).await;
            // Gives the connection back to the pool.
            drop(session.lease.borrow_mut().take());
            ended
        } else {
            let name = self.level;
            let sql = if saves {
                format!("RELEASE s{name}")
            } else {
                format!("ROLLBACK TO s{name}; RELEASE s{name}")
            };
            session
                .with(async |lease| lease.script(&sql).await.map(drop))
                .await
        };
        if commit {
            ended?;
            if has_failed {
                return Err(failed(
                    "the transaction was rolled back, because a query inside it failed",
                ));
            }
        }
        // An exception is already on its way, and it explains more than a failed rollback.
        Ok(Answer::Left)
    }
}

// Results ---------------------------------------------------------------------------------------

impl Answer {
    /// Converts the answer into a value.
    pub fn into_value(self, vm: &mut Vm) -> Result {
        match self {
            Self::Count(count) => Ok(Value::big(count.into())),
            Self::Entered(transaction) => Ok(database(Object::Transaction(transaction))),
            Self::Left => Ok(Value::Bool(false)),
            Self::Rows(rows, Form::All, kind) => {
                let names = names(rows.first())?;
                let rows = rows
                    .iter()
                    .map(|row| dict(row, &names))
                    .collect::<Result<_>>()?;
                let rows = Value::list(rows);
                kind.map_or(Ok(rows.clone()), |kind| {
                    shape::convert_items(vm, rows, &kind)
                })
            }
            Self::Rows(rows, form, kind) => {
                let Some(row) = rows.first() else {
                    return Ok(Value::None);
                };
                let value = if matches!(form, Form::One) {
                    dict(row, &names(Some(row))?)?
                } else if row.is_empty() {
                    Value::None
                } else {
                    cell(row, 0)?
                };
                match kind {
                    Some(kind) => shape::convert(vm, value, &kind),
                    None => Ok(value),
                }
            }
        }
    }
}

/// Returns the column names as keys.
fn names(row: Option<&Row>) -> Result<Vec<Value>> {
    let columns = row.map_or(&[][..], Row::columns);
    for (index, column) in columns.iter().enumerate() {
        if columns[..index].iter().any(|it| it.name() == column.name()) {
            let name = column.name();
            return Err(raise(
                "PostgresError",
                format!("the query returns two columns named `{name}`, rename one with `AS`"),
            ));
        }
    }
    Ok(columns.iter().map(|it| Value::str(it.name())).collect())
}

fn dict(row: &Row, names: &[Value]) -> Result {
    let mut items = Dict::default();
    for (index, name) in names.iter().enumerate() {
        items.insert(name.clone(), cell(row, index)?)?;
    }
    Ok(Value::dict(items))
}

fn cell(row: &Row, index: usize) -> Result {
    let decoded = row.try_get::<_, codec::Cell>(index);
    decoded.map(|cell| cell.0).map_err(|error| {
        let name = row.columns()[index].name();
        let cause = error
            .into_source()
            .map_or_else(|| "cannot be read".to_string(), |cause| cause.to_string());
        raise("PostgresError", format!("column `{name}`: {cause}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_source;
    use crate::tests::{exchange, start_server};

    /// Address of a server for tests, such as `postgres://user:password@localhost/test`.
    const SERVER: &str = "RSLPYTHON_TEST_POSTGRES";

    #[test]
    fn finds_first_words() {
        assert_eq!(first_word("  SELECT 1"), "select");
        assert_eq!(first_word("begin;"), "begin");
        assert_eq!(first_word("(select 1)"), "");
    }

    #[test]
    fn explains_wrong_use() {
        let output = run_source(
            r#"
import postgres

def show(work):
    try:
        work()
    except Exception as err:
        print(type(err).__name__, err)

show(lambda: postgres.Pool("localhost"))
show(lambda: postgres.Pool("postgres://localhost/a?nope=1"))
show(lambda: postgres.Pool("postgres://localhost/a", size=0))
db = postgres.Pool("postgres://me:secret@127.0.0.1:1/a", timeout=5)
print(db)
show(lambda: db.query("select 1", 5))
show(lambda: db.query("select 1", [], 5))
show(lambda: db.execute("begin"))
show(lambda: db.execute("commit; select 1"))
show(lambda: db.transaction("chaos"))
show(lambda: db.transaction().query("select 1"))
try:
    db.query("select 1")
except postgres.PostgresError as err:
    print("refused" in str(err), err.code)
db.close()
show(lambda: db.query("select 1"))
"#,
        );
        let errors = output.diagnostics.diagnostics();
        assert!(errors.is_empty(), "{errors:?}");
        insta::assert_snapshot!(output.stdout);
    }

    #[test]
    fn works_with_a_server() {
        let Ok(url) = std::env::var(SERVER) else {
            eprintln!("skipped: {SERVER} is not set");
            return;
        };
        let source = include_str!("../../../tests/postgres/client.rspy");
        let output = run_source(&source.replace("SERVER_URL", &url));
        let errors = output.diagnostics.diagnostics();
        assert!(errors.is_empty(), "{errors:?}");
        insta::assert_snapshot!(output.stdout);
    }

    #[test]
    fn works_in_handlers() {
        let Ok(url) = std::env::var(SERVER) else {
            eprintln!("skipped: {SERVER} is not set");
            return;
        };
        let port = start_server(|port| {
            include_str!("../../../tests/postgres/server.rspy")
                .replace("SERVER_URL", &url)
                .replace("PORT", &port.to_string())
        });
        let get = |path: &str| {
            let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
            exchange(port, &[&request])
        };
        assert!(get("/item/5").ends_with("{\"id\":5,\"name\":\"item 5\"}"));
        // One worker and one thread, yet the queries overlap.
        let started = std::time::Instant::now();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert!(get("/slow").ends_with("slow")));
            }
        });
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(get("/add?fail=").ends_with("added"));
        assert!(get("/add?fail=yes").contains("409"));
        assert!(get("/count").ends_with("11"));
        assert!(get("/forgotten").starts_with("HTTP/1.1 500"));
    }
}
