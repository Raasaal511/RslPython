//! Signals that ask the server to stop.

use std::sync::{LazyLock, OnceLock};
use std::thread;

use tokio::sync::watch;

static STOP: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::Sender::new(false));
static WATCHER: OnceLock<()> = OnceLock::new();

/// Waits until the process is asked to stop.
pub async fn requested() {
    let mut stop = STOP.subscribe();
    // The sender is never dropped, so this fails only together with the process.
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Starts to watch for `SIGTERM` and Ctrl-C. The second signal ends the process at once.
pub fn watch() {
    WATCHER.get_or_init(|| {
        let watcher = thread::Builder::new().name("rslpython-signals".to_string());
        // Without the thread signals end the process in the usual way.
        let _ = watcher.spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build();
            if let Ok(runtime) = runtime {
                let _ = runtime.block_on(listen());
            }
        });
    });
}

#[cfg(unix)]
async fn listen() -> std::io::Result<()> {
    use futures_util::future::select;
    use std::pin::pin;
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        select(pin!(terminate.recv()), pin!(interrupt.recv())).await;
        received();
    }
}

#[cfg(windows)]
async fn listen() -> std::io::Result<()> {
    use futures_util::future::select;
    use std::pin::pin;
    use tokio::signal::windows::{ctrl_break, ctrl_c};

    let mut interrupt = ctrl_c()?;
    let mut stop = ctrl_break()?;
    loop {
        select(pin!(interrupt.recv()), pin!(stop.recv())).await;
        received();
    }
}

fn received() {
    if STOP.send_replace(true) {
        std::process::exit(130);
    }
}
