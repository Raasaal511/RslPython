//! Connections shared by every worker of the process.

use std::collections::HashMap;
use std::fmt;
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::try_join_all;
use futures_util::stream::TryStreamExt;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::runtime::Runtime;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, Config, Row, SimpleQueryMessage, Statement};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::codec;
use crate::error::{Result, raise};
use crate::task::Failure;
use crate::value::Value;

/// A connection that was not used for longer may have been dropped by a firewall on the way.
const MAX_IDLE: Duration = Duration::from_secs(300);
/// Prepared statements kept by one connection.
const MAX_STATEMENTS: usize = 500;
/// Rows that `execute_many` sends before it waits for answers.
const BATCH: usize = 500;

pub type Outcome<T> = std::result::Result<T, Failure>;

/// Threads that read and write the sockets, so a busy worker does not hold up the others.
static RUNTIME: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("rslpython-postgres")
        .enable_io()
        .enable_time()
        .build()
});

pub fn runtime() -> Outcome<&'static Runtime> {
    RUNTIME
        .as_ref()
        .map_err(|error| failed(format!("cannot start a thread: {error}")))
}

/// Failure that did not come from the server.
pub fn failed(message: impl Into<String>) -> Failure {
    Failure::new("PostgresError", message)
}

/// Describes an error of the client or the server.
pub fn failure(error: &tokio_postgres::Error) -> Failure {
    let Some(error) = error.as_db_error() else {
        let mut message = error.to_string();
        let mut source = std::error::Error::source(error);
        while let Some(cause) = source {
            let cause_text = cause.to_string();
            if !message.contains(&cause_text) {
                message = format!("{message}: {cause_text}");
            }
            source = cause.source();
        }
        if message.contains("UnknownIssuer") {
            message.push_str(", add `sslrootcert=path` with its certificate to the URL");
        }
        return failed(message);
    };
    let mut message = error.message().to_string();
    if let Some(detail) = error.detail() {
        message = format!("{message}: {detail}");
    }
    let details = [
        ("code", Some(error.code().code())),
        ("detail", error.detail()),
        ("hint", error.hint()),
        ("table", error.table()),
        ("column", error.column()),
        ("constraint", error.constraint()),
    ];
    let mut failure = failed(message);
    failure.details = details
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?.to_string())))
        .collect();
    failure
}

/// Set of connections to one database.
pub struct Pool {
    config: Config,
    tls: MakeRustlsConnect,
    size: usize,
    /// Longest wait for a connection, and longest query.
    limit: Duration,
    idle: Mutex<Vec<(Instant, Connection)>>,
    /// One permit for every connection that may be taken.
    permits: Semaphore,
}

struct Connection {
    client: Client,
    statements: HashMap<String, Statement>,
}

impl fmt::Debug for Pool {
    /// Leaves out the settings, because they contain the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Pool {
    /// Reads the settings. The first query opens the first connection.
    pub fn new(url: &str, size: usize, limit: Duration) -> Result<Self> {
        let invalid = |message: String| raise("ValueError", format!("Pool() URL: {message}"));
        if !url.starts_with("postgres://") && !url.starts_with("postgresql://") {
            return Err(invalid(
                "expected postgres://user:password@host/database".to_string(),
            ));
        }
        let (base, query) = url.split_once('?').unwrap_or((url, ""));
        let mut kept = Vec::new();
        let mut verify = false;
        let mut root = None;
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            match pair.split_once('=') {
                Some(("sslmode", "require" | "verify-ca" | "verify-full")) => {
                    verify = true;
                    kept.push("sslmode=require");
                }
                Some(("sslrootcert", "system")) => verify = true,
                Some(("sslrootcert", path)) => {
                    verify = true;
                    root = Some(path.replace("%2F", "/").replace("%20", " "));
                }
                _ => kept.push(pair),
            }
        }
        let mut config: Config = format!("{base}?{}", kept.join("&"))
            .parse()
            .map_err(|error| invalid(failure(&error).message))?;
        if config.get_application_name().is_none() {
            config.application_name("rslpython");
        }
        Ok(Self {
            config,
            tls: tls(verify, root.as_deref()).map_err(invalid)?,
            size,
            limit,
            idle: Mutex::new(Vec::new()),
            permits: Semaphore::new(size),
        })
    }

    /// Closes the connections. Those in use close when their work is done.
    pub fn close(&self) {
        self.permits.close();
        self.idle().clear();
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<(Instant, Connection)>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reuse(&self) -> Option<Connection> {
        loop {
            let (since, connection) = self.idle().pop()?;
            if since.elapsed() < MAX_IDLE && !connection.client.is_closed() {
                return Some(connection);
            }
        }
    }

    /// Takes a free connection or opens one.
    pub async fn acquire(self: &Arc<Self>) -> Outcome<Lease> {
        let seconds = self.limit.as_secs();
        timeout(self.limit, self.permits.acquire())
            .await
            .map_err(|_| {
                let size = self.size;
                let busy = if size == 1 {
                    "the only connection is".to_string()
                } else {
                    format!("all {size} connections are")
                };
                Failure::new("TimeoutError", format!("{busy} busy for {seconds} s"))
            })?
            .map_err(|_| failed("the pool is closed"))?
            .forget();
        // From here on the lease owns the permit and gives it back, even if connecting fails.
        let mut lease = Lease {
            pool: Arc::clone(self),
            connection: self.reuse(),
            running: false,
            in_transaction: false,
        };
        if lease.connection.is_none() {
            let connected = timeout(self.limit, self.connect()).await.map_err(|_| {
                let message =
                    format!("the database did not accept a connection within {seconds} s");
                Failure::new("TimeoutError", message)
            })?;
            lease.connection = Some(connected?);
        }
        Ok(lease)
    }

    async fn connect(&self) -> Outcome<Connection> {
        let (config, tls) = (self.config.clone(), self.tls.clone());
        let connected = runtime()?.spawn(async move {
            let (client, connection) = config.connect(tls).await?;
            // The connection ends on its own when the client is dropped.
            tokio::spawn(connection);
            Ok(client)
        });
        let client = connected
            .await
            .map_err(|_| failed("the database thread stopped"))?
            .map_err(|error: tokio_postgres::Error| failure(&error))?;
        Ok(Connection {
            client,
            statements: HashMap::new(),
        })
    }
}

/// Connection in use. Dropping it gives it back.
pub struct Lease {
    pool: Arc<Pool>,
    connection: Option<Connection>,
    /// A query did not finish.
    running: bool,
    in_transaction: bool,
}

impl fmt::Debug for Lease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Lease")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            self.give_back(connection);
        }
        self.pool.permits.add_permits(1);
    }
}

impl Lease {
    fn give_back(&self, connection: Connection) {
        if self.running {
            // Nobody waits for the answer any more, so the server should not work on it.
            let (token, tls) = (connection.client.cancel_token(), self.pool.tls.clone());
            if let Ok(runtime) = runtime() {
                runtime.spawn(async move { token.cancel_query(tls).await });
            }
        }
        let reusable = !self.running
            && !self.in_transaction
            && !connection.client.is_closed()
            && !self.pool.permits.is_closed();
        if reusable {
            self.pool.idle().push((Instant::now(), connection));
        }
    }

    /// Runs work on the connection, but no longer than the pool allows.
    async fn limited<T>(&mut self, work: impl AsyncFnOnce(&mut Self) -> Outcome<T>) -> Outcome<T> {
        let limit = self.pool.limit;
        self.running = true;
        // After a timeout `running` stays set, and the connection is closed instead of reused.
        let finished = timeout(limit, work(self)).await.map_err(|_| {
            let seconds = limit.as_secs();
            Failure::new(
                "TimeoutError",
                format!("the query took longer than {seconds} s and was cancelled"),
            )
        })?;
        self.running = false;
        finished
    }

    /// Returns true when the connection can no longer be used.
    pub const fn is_broken(&self) -> bool {
        self.running
    }

    fn connection(&mut self) -> Outcome<&mut Connection> {
        self.connection
            .as_mut()
            .ok_or_else(|| failed("the connection is closed"))
    }

    async fn statement(&mut self, sql: &str) -> Outcome<Statement> {
        let connection = self.connection()?;
        if let Some(statement) = connection.statements.get(sql) {
            return Ok(statement.clone());
        }
        let prepared = connection.client.prepare(sql).await;
        let statement = prepared.map_err(|error| failure(&error))?;
        if connection.statements.len() >= MAX_STATEMENTS {
            connection.statements.clear();
        }
        connection
            .statements
            .insert(sql.to_string(), statement.clone());
        Ok(statement)
    }

    /// Runs one statement and returns its rows and the number of rows it touched.
    pub async fn query(&mut self, sql: &str, args: &[Value]) -> Outcome<(Vec<Row>, u64)> {
        self.limited(async |lease| {
            loop {
                let known = lease.connection()?.statements.contains_key(sql);
                let statement = lease.statement(sql).await?;
                let params = codec::params(statement.params(), args)?;
                let finished = async {
                    let stream = lease.connection.as_ref().map(|it| &it.client);
                    let Some(client) = stream else {
                        return Ok((Vec::new(), 0));
                    };
                    let mut rows = pin!(client.query_raw(&statement, params).await?);
                    let mut found = Vec::new();
                    while let Some(row) = rows.try_next().await? {
                        found.push(row);
                    }
                    Ok((found, rows.rows_affected().unwrap_or(0)))
                }
                .await;
                let error: tokio_postgres::Error = match finished {
                    Ok(answer) => return Ok(answer),
                    Err(error) => error,
                };
                if is_stale(&error) {
                    lease.connection()?.statements.remove(sql);
                    // Nothing ran yet. Inside a transaction the error already ended it.
                    if known && !lease.in_transaction {
                        continue;
                    }
                }
                return Err(failure(&error));
            }
        })
        .await
    }

    /// Runs statements without parameters, separated by `;`.
    pub async fn script(&mut self, sql: &str) -> Outcome<u64> {
        self.limited(async |lease| {
            let answers = lease.connection()?.client.simple_query(sql).await;
            let answers = answers.map_err(|error| failure(&error))?;
            let last = answers.iter().rev().find_map(|answer| match answer {
                SimpleQueryMessage::CommandComplete(count) => Some(*count),
                _ => None,
            });
            Ok(last.unwrap_or(0))
        })
        .await
    }

    /// Runs one statement for every set of arguments.
    pub async fn many(&mut self, sql: &str, rows: &[Vec<Value>]) -> Outcome<u64> {
        let statement = self
            .limited(async |lease| lease.statement(sql).await)
            .await?;
        let mut total = 0;
        for batch in rows.chunks(BATCH) {
            let params = batch
                .iter()
                .map(|args| codec::params(statement.params(), args))
                .collect::<Outcome<Vec<_>>>()?;
            let counts = self
                .limited(async |lease| {
                    let client = &lease.connection()?.client;
                    // All are sent at once, so the batch takes one trip to the server.
                    let sent = params
                        .into_iter()
                        .map(|params| client.execute_raw(&statement, params));
                    try_join_all(sent).await.map_err(|error| failure(&error))
                })
                .await?;
            total += counts.iter().sum::<u64>();
        }
        Ok(total)
    }

    /// Starts a transaction.
    pub async fn begin(&mut self, sql: &str) -> Outcome<()> {
        // Set first: after a failure the state of the connection is unknown.
        self.in_transaction = true;
        self.script(sql).await.map(drop)
    }

    /// Ends the transaction, after which the connection can be reused.
    pub async fn end(&mut self, commit: bool) -> Outcome<()> {
        let ended = self
            .script(if commit { "COMMIT" } else { "ROLLBACK" })
            .await;
        // The server ends the transaction even when a deferred check fails `COMMIT`.
        self.in_transaction = false;
        ended.map(drop)
    }
}

/// Returns true when a prepared statement no longer fits the tables it uses.
fn is_stale(error: &tokio_postgres::Error) -> bool {
    error.as_db_error().is_some_and(|error| {
        error.code() == &SqlState::INVALID_SQL_STATEMENT_NAME
            || error.routine() == Some("RevalidateCachedQuery")
    })
}

// TLS --------------------------------------------------------------------------------------------

/// Like `libpq`, encrypts without checking the server unless the URL asks for TLS.
fn tls(verify: bool, root: Option<&str>) -> std::result::Result<MakeRustlsConnect, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let verifier: Arc<dyn ServerCertVerifier> = if verify {
        let mut roots = RootCertStore::empty();
        if let Some(path) = root {
            let unreadable = |error| format!("cannot read sslrootcert `{path}`: {error}");
            for certificate in CertificateDer::pem_file_iter(path).map_err(unreadable)? {
                roots
                    .add(certificate.map_err(unreadable)?)
                    .map_err(|error| format!("invalid sslrootcert `{path}`: {error}"))?;
            }
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()
            .map_err(|error| format!("invalid sslrootcert: {error}"))?
    } else {
        Arc::new(Unverified(Arc::clone(&provider)))
    };
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

/// Accepts any certificate. Without `sslmode=require` even an unencrypted server is accepted.
#[derive(Debug)]
struct Unverified(Arc<CryptoProvider>);

impl ServerCertVerifier for Unverified {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        rustls::crypto::verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
