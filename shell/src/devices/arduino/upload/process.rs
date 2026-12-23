//! Spawning the Arduino CLI and streaming its output live.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

use super::Arduino;
use crate::ansi;
use crate::notification::Notification;
use crate::devices::upload::{configure_killable, SendStd};

impl Arduino {
    /// Spawn arduino-cli, stream stdout/stderr through sendstd with progress and
    /// abort handling. Returns (exit_code, captured_log_tail).
    ///
    /// `progress_label` drives a `Notification` (indicatif spinner) — the same
    /// percentage that is reported via `sendstd(_, Some(fraction))` is also
    /// surfaced on the bar.
    pub(super) fn spawn_stream(
        &self,
        args: &[OsString],
        sendstd: &mut SendStd,
        color_build: bool,
        progress_label: &str,
    ) -> Result<(Option<i32>, String), String> {
        self.spawn_program(&self.arduino_cli_path, args, sendstd, color_build, progress_label)
    }

    /// Same as [`Arduino::spawn_stream`], but for an arbitrary program.
    ///
    /// Split out so the streaming behaviour can be exercised with a stand-in
    /// executable (see `spawn_stream_forwards_output_before_the_child_exits`).
    pub(super) fn spawn_program(
        &self,
        program: &Path,
        args: &[OsString],
        sendstd: &mut SendStd,
        color_build: bool,
        progress_label: &str,
    ) -> Result<(Option<i32>, String), String> {
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        if self.src_kit_profile && program == self.arduino_cli_path {
            cmd.env_remove("ARDUINO_DIRECTORIES_USER")
                .env_remove("ARDUINO_DIRECTORIES_DATA")
                .env_remove("ARDUINO_DIRECTORIES_DOWNLOADS");
        }
        if let Some(parent) = program.parent() {
            cmd.current_dir(parent);
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        configure_killable(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| crate::toolchain::launch_failure_message(program, &e))?;

        let abort = self.abort.clone();
        let pid = child.id();
        let done = Arc::new(AtomicBool::new(false));
        let done2 = done.clone();
        // The watcher owns its own handle so the main loop can keep polling the
        // abort flag below.
        let abort_for_watcher = abort.clone();
        let watcher = std::thread::spawn(move || loop {
            if done2.load(Ordering::Relaxed) {
                break;
            }
            if abort_for_watcher.load(Ordering::Relaxed) {
                #[cfg(windows)]
                {
                    let mut cmd = std::process::Command::new("taskkill");
                    cmd.args(["/pid", &pid.to_string(), "/f", "/t"]);
                    configure_killable(&mut cmd);
                    let _ = cmd.status();
                }
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGTERM);
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        });

        // indicatif spinner on stderr; carries the current percentage.
        let notif = Notification::spinner(progress_label);

        // Drain stdout and stderr concurrently, and forward every line to the
        // client *as soon as it arrives*.
        //
        // Two requirements have to hold at the same time:
        //
        // 1. No pipe deadlock. Reading stdout to EOF before touching stderr
        //    deadlocks whenever the child writes more than the pipe buffer
        //    (~64 KB) to stderr while stdout is still open: the child blocks
        //    on stderr, the parent blocks on stdout, and the process is
        //    eventually killed with a bogus exit code. Each pipe therefore gets
        //    its own reader thread.
        //
        // 2. Real-time streaming. The reader threads must not buffer the whole
        //    output until the child exits. An ESP32-S3 compile takes minutes,
        //    so a buffered implementation leaves the GUI with a silent spinner
        //    for the entire build and the user sees no output at all - it
        //    looks exactly like `arduino-cli` failed to start.
        //
        // Both pipes feed a single channel; the main thread pops lines from
        // it and streams them out. The channel is unbounded, so a slow
        // consumer never blocks the reader threads (which would re-introduce
        // the pipe deadlock).
        let (tx, rx) = mpsc::channel::<(bool, String)>();

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let stdout_handle = stdout.map(|out| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                Self::pump_pipe(out, false, &tx);
            })
        });
        let stderr_handle = stderr.map(|err| {
            let tx = tx.clone();
            std::thread::spawn(move || {
                Self::pump_pipe(err, true, &tx);
            })
        });
        // Drop the parent handle so the channel closes once both readers are
        // done - that is the signal for the receive loop to end.
        drop(tx);

        let mut build_log = String::new();
        // The child's exit status is captured here so the loop can stop as soon
        // as the child is gone, even if a grandchild still holds the pipe open.
        let mut status: Option<std::process::ExitStatus> = None;
        loop {
            // A timeout keeps the loop responsive to the abort flag even when
            // the child produces no output at all.
            let received = match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(item) => Some(item),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let Some((is_stderr, data)) = received else {
                // Idle tick: honour an abort request and reap an exited child.
                if abort.load(Ordering::Relaxed) {
                    break;
                }
                match child.try_wait() {
                    Ok(Some(exit)) => {
                        status = Some(exit);
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        return Err(error.to_string());
                    }
                }
                continue;
            };
            Self::append_log(&mut build_log, &data);
            let prog = Self::flash_progress_from_text(&data);
            if let Some(p) = prog {
                notif.set_fraction(p);
            }
            if is_stderr {
                sendstd(&format!("{}{}", ansi::RED, data), prog);
            } else if color_build {
                let painted = if data.contains("Sketch uses") || data.contains("Global variables")
                {
                    format!("{}{}", ansi::GREEN_DARK, data)
                } else {
                    format!("{}{}", ansi::CLEAR, data)
                };
                sendstd(&painted, prog);
            } else {
                sendstd(&data, prog);
            }
        }

        // The readers reached EOF (channel disconnected) - the child is done
        // writing, so it can be reaped.
        if let Some(handle) = stdout_handle {
            let _ = handle.join();
        }
        if let Some(handle) = stderr_handle {
            let _ = handle.join();
        }

        let status = match status {
            Some(status) => status,
            None => child.wait().map_err(|e| e.to_string())?,
        };
        done.store(true, Ordering::Relaxed);
        let _ = watcher.join();

        // killed process → exit code None (Aborted)
        let code = if self.abort.load(Ordering::Relaxed) {
            notif.finish_warn("Aborted");
            None
        } else {
            match status.code() {
                Some(0) => {
                    notif.finish_ok("Done");
                    Some(0)
                }
                Some(other) => {
                    notif.finish_err(&format!("Failed (exit {})", other));
                    Some(other)
                }
                None => {
                    notif.finish_err("Exited abnormally");
                    None
                }
            }
        };
        Ok((code, build_log))
    }

    /// Read a child pipe line by line and forward every line to `tx` as soon
    /// as it is read.
    ///
    /// The reader never blocks on the consumer: the channel is unbounded, so
    /// the child is never held back by a slow GUI. That matters because a
    /// blocked reader fills the OS pipe buffer, and a full pipe blocks the
    /// child - which is the deadlock this design exists to avoid.
    pub(super) fn pump_pipe<R: std::io::Read + Send + 'static>(
        reader: R,
        is_stderr: bool,
        tx: &Sender<(bool, String)>,
    ) {
        let reader = BufReader::new(reader);
        for line in reader.lines() {
            let Ok(line) = line else {
                // A read error (invalid UTF-8, closed pipe) ends this pipe.
                break;
            };
            if tx.send((is_stderr, format!("{}\n", line))).is_err() {
                // The consumer is gone - stop reading.
                break;
            }
        }
    }

    pub(super) fn flash_progress_from_text(text: &str) -> Option<f64> {
        // last NN% token
        let mut last: Option<i64> = None;
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                // walk back over optional whitespace then digits
                let mut j = i;
                while j > 0 && (bytes[j - 1] == b' ') {
                    j -= 1;
                }
                let mut k = j;
                while k > 0 && bytes[k - 1].is_ascii_digit() {
                    k -= 1;
                }
                if k < j {
                    if let Ok(n) = text[k..j].parse::<i64>() {
                        last = Some(n);
                    }
                }
            }
            i += 1;
        }
        last.map(|n| (n as f64 / 100.0).clamp(0.0, 1.0))
    }

    pub(super) fn append_log(buf: &mut String, chunk: &str) {
        buf.push_str(chunk);
        if buf.len() > 256 * 1024 {
            let start = buf.len() - 256 * 1024;
            *buf = buf[start..].to_string();
        }
    }

}
