//! Running child processes with a time limit, so that a hung agent or command fails the run
//! instead of stalling it.

use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Reads `r` to the end. With `tee`, also writes each chunk there as it arrives, so the file
/// holds everything up to the moment a hung process is stopped.
fn drain<R: Read + Send + 'static>(r: Option<R>, mut tee: Option<std::fs::File>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = r {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = r.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(f) = tee.as_mut() {
                    let _ = f.write_all(&chunk[..n]);
                }
            }
        }
        buf
    })
}

/// Stops the child and everything it started: the child leads its own process group.
fn kill_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{}", child.id())])
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Starts `cmd` with piped stdout (and stderr unless `inherit_stderr`), writes `input` to its
/// stdin, and waits at most `limit`. `what` names the process in error messages.
pub fn run(
    cmd: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
    inherit_stderr: bool,
    what: &str,
) -> Result<Output, String> {
    run_tee(cmd, input, limit, inherit_stderr, what, None)
}

/// `run`, also copying stdout into the file `tee` as it arrives.
pub fn run_tee(
    cmd: &mut Command,
    input: Option<&[u8]>,
    limit: Duration,
    inherit_stderr: bool,
    what: &str,
    tee: Option<&std::path::Path>,
) -> Result<Output, String> {
    let tee = match tee {
        Some(p) => Some(std::fs::File::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(if inherit_stderr { Stdio::inherit() } else { Stdio::piped() });
    let mut child = cmd.spawn().map_err(|e| format!("cannot start {what}: {e}"))?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let input = input.to_vec();
        // Written from a thread, so a child that does not read its input cannot block us.
        thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let out = drain(child.stdout.take(), tee);
    let err = drain(child.stderr.take(), None);
    let start = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| format!("{what}: {e}"))? {
            Some(status) => break status,
            None if start.elapsed() >= limit => {
                kill_group(&mut child);
                let _ = child.wait();
                return Err(format!(
                    "ERROR: {what} did not finish within {}s and was stopped",
                    limit.as_secs()
                ));
            }
            None => thread::sleep(Duration::from_millis(50)),
        }
    };
    Ok(Output { status, stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}
