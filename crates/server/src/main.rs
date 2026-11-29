//! `sw-server`: the headless backend on its own. See the library docs for the API.
//!
//!   sw-server [--pipeline FILE] [--skills DIR] [--library DIR] [--web DIR] [--port N] [--open]

use std::path::PathBuf;
use std::process::Stdio;
use sw_server::{start, Options};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut opts = Options::defaults();
    if let Some(p) = arg(&args, "--pipeline") {
        opts.pipeline = PathBuf::from(p);
    }
    if let Some(s) = arg(&args, "--skills") {
        opts.skills = PathBuf::from(s);
    }
    if let Some(l) = arg(&args, "--library") {
        opts.library = PathBuf::from(l);
    }
    if let Some(w) = arg(&args, "--web") {
        opts.web = Some(PathBuf::from(w));
    }
    if let Some(p) = arg(&args, "--port").and_then(|p| p.parse().ok()) {
        opts.port = p;
    }
    let pipeline = opts.pipeline.clone();
    let web = opts.web.clone();
    let (addr, task) = start(opts).await.unwrap_or_else(|e| {
        eprintln!("sw-server: cannot start with {}: {e}", pipeline.display());
        std::process::exit(2);
    });
    eprintln!(
        "sw-server: http://{addr}  pipeline {}{}",
        pipeline.display(),
        web.map(|w| format!("  web {}", w.display())).unwrap_or_default()
    );
    if args.iter().any(|a| a == "--open") {
        let _ = std::process::Command::new("xdg-open")
            .arg(format!("http://{addr}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    let _ = task.await;
}
