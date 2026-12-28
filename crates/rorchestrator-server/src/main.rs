//! The server as a program.

mod cli;
mod terminal;
use std::io::IsTerminal;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn main() -> ExitCode {
    #[cfg(unix)]
    if let Some(code) = rorchestrator_server::mitm::helper::main() {
        return code;
    }
    if let Some(code) = rorchestrator_exec::executors::devin_cli::maybe_run_mcp_stdio() {
        return code;
    }
    // Load only the launch directory's file, before Tokio starts any threads.
    // Existing process variables take precedence.
    match std::fs::read(".env") {
        Ok(bytes) => {
            // A NUL would make set_var panic with the value in its message.
            // Parse errors may include the whole line, so never print them.
            if bytes.contains(&0) || dotenvy::from_read(bytes.as_slice()).is_err() {
                eprintln!("Invalid .env file. Check the encoding, variable names and quoting.");
                return ExitCode::FAILURE;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("Cannot read .env: {e}");
            return ExitCode::FAILURE;
        }
    }
    run()
}

#[tokio::main]
async fn run() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(rorchestrator_server::console_log::TeeWriter)
        .init();
    let options = match cli::parse().await {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let port = options
        .get("--port")
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(rorchestrator_server::port);
    let host = options
        .get("--host")
        .cloned()
        .or_else(|| std::env::var("HOSTNAME").ok().and_then(address))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "0.0.0.0".into());
    if options.contains_key("--tray") {
        if options
                .get("--host")
                .is_some_and(|h| h != "127.0.0.1" && h != "localhost")
        {
            eprintln!("In the tray, ROrchestrator only works on this computer. Leave out --host, or start it without --tray.");
            return ExitCode::FAILURE;
        }
        return tray(port);
    }
    let interactive = std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && !options.contains_key("--no-browser");
    rorchestrator_server::console_log::set_stdout(!interactive || options.contains_key("--log"));
    let hide = Arc::new(AtomicBool::new(false));
    let requested = hide.clone();
    let local_only = matches!(host.as_str(), "127.0.0.1" | "localhost");
    let stop = async move {
        tokio::select! {
            ()=shutdown_signal()=>{}
            tray=terminal::launcher(port,local_only),if interactive=>{requested.store(tray,Ordering::Release);}
        }
    };
    match rorchestrator_server::serve(&host, port, stop).await {
        Ok(()) if let Some(code) = rorchestrator_server::update::restart() => code,
        Ok(()) if hide.load(Ordering::Acquire) => tray(port),
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // The log does not reach a terminal that shows the menu.
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

/// Many systems export the name of the computer as HOSTNAME, which is not an address to listen on.
fn address(host: String) -> Option<String> {
    let host = host.trim();
    (host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok()).then(|| host.into())
}

#[test]
fn the_name_of_the_computer_is_no_address() {
    for good in ["127.0.0.1", "0.0.0.0", "::1", "localhost", " 192.0.2.7 "] {
        assert_eq!(address(good.into()).as_deref(), Some(good.trim()));
    }
    for name in ["laptop", "f3a1b2c4d5e6", "host.example", "", "1.2.3"] {
        assert_eq!(address(name.into()), None, "{name}");
    }
}

fn tray(port: u16) -> ExitCode {
    match terminal::desktop(port).and_then(|path| {
        std::process::Command::new(path)
            .arg("--tray")
            .spawn()
            .map_err(|e| e.to_string())
    }) {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}


/// SIGINT or SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    // Closing the console window, signing out and shutting down.
    #[cfg(windows)]
    let term = async {
        use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
        match (ctrl_close(), ctrl_logoff(), ctrl_shutdown()) {
            (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) => tokio::select! {
                _ = close.recv() => {}
                _ = logoff.recv() => {}
                _ = shutdown.recv() => {}
            },
            _ => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = term => {}
    }
}
