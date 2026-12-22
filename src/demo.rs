//! Exercise the real journal without opening a socket or reading live settings.

#[cfg(unix)]
pub(super) fn run() -> Result<(), &'static str> {
    use super::{Failure, Ledger};
    use std::{fs::Permissions, os::unix::fs::PermissionsExt};

    const MODEL: &str = "example/demo:free";
    const LIMIT: u32 = 4;
    let dir = tempfile::Builder::new()
        .prefix("rr-demo-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .map_err(|_| "cannot create a private demo directory")?;
    let path = dir
        .path()
        .canonicalize()
        .map_err(|_| "cannot resolve the demo directory")?
        .join("ledger");

    Ledger::init(&path, MODEL, LIMIT)?;
    println!("Offline demo (no provider requests)");
    {
        let mut ledger = Ledger::open(&path, MODEL, LIMIT)?;
        println!(
            "New ledger      remaining={} state={}",
            ledger.remaining(),
            ledger.state()
        );
        // Simulate losing the response after a durable debit. No settlement is written.
        let _pending = ledger
            .begin(1, true, true)
            .map_err(|_| "demo debit failed")?;
    }

    let mut reopened = Ledger::open(&path, MODEL, LIMIT)?;
    println!(
        "After reopen    remaining={} state={}",
        reopened.remaining(),
        reopened.state()
    );
    if !matches!(reopened.begin(1, true, true), Err(Failure::Halted)) {
        return Err("expected the pending debit to block another request");
    }
    println!("Retry blocked. The first request has no verified receipt.");
    Ok(())
}

#[cfg(not(unix))]
pub(super) fn run() -> Result<(), &'static str> {
    Err("the private ledger requires Unix")
}
