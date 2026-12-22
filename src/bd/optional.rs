//! A dropped UI request cancels queued and running optional reads. Keep
//! draining both pipes during stdin writes and reap the child before returning.
use super::{CommandResult, CommandRunner, Route};
use std::{
    io::{self, Read, Write},
    process::Stdio,
    sync::Weak,
    thread,
    time::{Duration, Instant},
};

pub(crate) struct Reader {
    pub route: Route,
    pub owner: Weak<()>,
    pub request: Weak<()>,
}
impl Reader {
    fn active(&self) -> bool {
        self.owner.strong_count() > 0 && self.request.strong_count() > 0
    }
    pub(super) fn with_input(&self, args: &[&str], ids: &[String]) -> io::Result<CommandResult> {
        if !self.active() {
            return Err(io::Error::other("request cancelled"));
        }
        let mut command = self.route.command();
        command.args(args);
        self.execute(command, ids, Duration::from_secs(30))
    }

    pub(super) fn execute(
        &self,
        mut command: std::process::Command,
        ids: &[String],
        timeout: Duration,
    ) -> io::Result<CommandResult> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command
            .stdin(if ids.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let writer = stdin.map(|mut input| {
            let payload = ids.join("\n") + "\n";
            thread::spawn(move || input.write_all(payload.as_bytes()))
        });
        let out = thread::spawn(move || drain(stdout));
        let err = thread::spawn(move || drain(stderr));
        let start = Instant::now();
        // Keep the leader unreaped while pipes are held. Its process group
        // cannot be reused before cancellation, even if a wrapper exits first.
        let success = loop {
            if !self.active() || start.elapsed() >= timeout {
                #[cfg(unix)]
                {
                    use rustix::process::{Pid, Signal, kill_process_group};
                    let _ = kill_process_group(Pid::from_child(&child), Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                // Escaped descendants can retain a pipe. Never join a
                // blocked reader on the cancellation path.
                return Err(io::Error::other(
                    "optional bd read timed out or was cancelled",
                ));
            }
            if out.is_finished()
                && err.is_finished()
                && writer.as_ref().is_none_or(thread::JoinHandle::is_finished)
            {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Ok(None) => {}
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(e);
                    }
                }
            }
            thread::sleep(Duration::from_millis(20));
        };
        if let Some(writer) = writer
            && success
        {
            writer.join().expect("stdin writer")?;
        }
        Ok(CommandResult {
            success,
            stdout: out.join().expect("stdout reader")?,
            stderr: err.join().expect("stderr reader")?,
        })
    }
}
fn drain(mut pipe: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)?;
    Ok(bytes)
}
impl CommandRunner for Reader {
    fn run(&self, args: &[&str]) -> io::Result<CommandResult> {
        self.with_input(args, &[])
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{process::Command, sync::Arc};

    #[test]
    fn batches_stdin_and_bounds_a_stalled_read() {
        let active = Arc::new(());
        let reader = Reader {
            route: Route::Direct,
            owner: Arc::downgrade(&active),
            request: Arc::downgrade(&active),
        };
        let output = reader
            .execute(
                Command::new("cat"),
                &["a".into(), "b".into()],
                Duration::from_secs(2),
            )
            .unwrap();
        assert_eq!(output.stdout, b"a\nb\n");
        let mut stalled = Command::new("sleep");
        stalled.arg("5");
        let start = Instant::now();
        let err = reader
            .execute(stalled, &[], Duration::from_millis(50))
            .err()
            .unwrap();
        assert!(err.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
