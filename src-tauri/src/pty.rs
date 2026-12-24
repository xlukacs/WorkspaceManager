// PTY core: the Rust counterpart of the old Electron terminalManager.ts.
// Spawn a shell in a pty, stream output, write input, resize and kill it.
// Deliberately free of Tauri types so it can be unit-tested headless.
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub type OutputHandler = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type ExitHandler = Arc<dyn Fn(&str, i32) + Send + Sync>;

/// Output is delivered at most once per interval. Each delivery wakes the
/// webview, so a chatty command used to cost one wake-up per read.
const FLUSH_INTERVAL: Duration = Duration::from_millis(8);
/// Unread output held per console. A full buffer pauses the reader, and with it
/// the command, instead of queueing in memory without bound.
const MAX_PENDING: usize = 128 * 1024;

#[derive(Default)]
struct PendingOutput {
    bytes: Vec<u8>,
    closed: bool,
}

/// Hands output from the thread reading the pty to the thread reporting it.
#[derive(Default)]
struct OutputPipe {
    pending: Mutex<PendingOutput>,
    changed: Condvar,
}

impl OutputPipe {
    fn push(&self, bytes: &[u8]) {
        let pending = self.pending.lock().unwrap();
        let mut pending = self.changed.wait_while(pending, |pending| pending.bytes.len() >= MAX_PENDING).unwrap();
        pending.bytes.extend_from_slice(bytes);
        self.changed.notify_all();
    }

    fn close(&self) {
        self.pending.lock().unwrap().closed = true;
        self.changed.notify_all();
    }

    /// Report output until the pipe closes. The first bytes after a pause go out
    /// immediately, so typing stays responsive; a stream is then batched.
    fn drain(&self, mut report: impl FnMut(&str)) {
        let mut batch: Vec<u8> = Vec::new();
        loop {
            let closed = {
                let pending = self.pending.lock().unwrap();
                let mut pending = self.changed.wait_while(pending, |pending| pending.bytes.is_empty() && !pending.closed).unwrap();
                batch.append(&mut pending.bytes);
                pending.closed
            };
            self.changed.notify_all();
            // A character split between two reads waits for its other half.
            let complete = if closed { batch.len() } else { complete_utf8_length(&batch) };
            if complete > 0 {
                report(&String::from_utf8_lossy(&batch[..complete]));
                batch.drain(..complete);
            }
            if closed {
                return;
            }
            std::thread::sleep(FLUSH_INTERVAL);
        }
    }
}

/// Length of `bytes` without an unfinished UTF-8 character at the end.
fn complete_utf8_length(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let index = bytes.len() - back;
        let width = match bytes[index] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            0x80..=0xBF => continue,
            _ => 1,
        };
        return if width > back { index } else { bytes.len() };
    }
    bytes.len()
}

struct PtySession {
    master: Box<dyn MasterPty + Send>,
    /// Shared so a write never holds the sessions lock while the child may
    /// stop reading (which would block kill/resize/shutdown too).
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: u32,
    /// Identifies this spawn: the exit thread only removes its own session.
    generation: u64,
}

/// Kill the tree, then close the console in a background thread. On Windows,
/// ClosePseudoConsole (dropping the master) blocks until every attached
/// process has exited before Windows 11 24H2, which freezes the app - the
/// Electron app worked around the same behavior in processTree.ts.
#[cfg(target_os = "windows")]
fn close_windows_session(session: PtySession) {
    let PtySession { master, writer, mut killer, pid, .. } = session;
    std::thread::spawn(move || {
        if pid != 0 {
            if let Ok(mut child) = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while child.try_wait().ok().flatten().is_none() && std::time::Instant::now() < deadline {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                let _ = child.kill();
            }
        }
        let _ = killer.kill();
        drop(writer);
        drop(master);
    });
}

/// The process group a pid belongs to (Linux reads /proc, others ask ps).
#[cfg(not(target_os = "windows"))]
fn process_group_of(pid: u32) -> Option<i32> {
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The command name in parentheses may contain spaces and parentheses.
        let rest = stat.rsplit_once(')')?.1;
        let mut fields = rest.split_whitespace();
        fields.next()?; // state
        fields.next()?.parse().ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = std::process::Command::new("ps").args(["-o", "pgid=", "-p", &pid.to_string()]).output().ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }
}

/// Stop the whole process tree, not just the shell. A dev server's children
/// outlive the shell otherwise, exactly like the Electron app's processTree.ts.
#[cfg(not(target_os = "windows"))]
fn kill_process_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    {
        // Only signal the process group when it is really our child's own
        // session: never a group that belongs to someone else.
        let group_leader = process_group_of(pid) == Some(pid as i32);
        if group_leader {
            let group = format!("-{pid}");
            let _ = std::process::Command::new("kill").args(["-TERM", &group]).status();
            let _ = std::process::Command::new("kill").args(["-KILL", &group]).status();
        }
        let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
}

pub struct SpawnOptions<'a> {
    pub id: &'a str,
    pub shell: &'a str,
    pub args: Vec<String>,
    pub cwd: &'a str,
    pub cols: u16,
    pub rows: u16,
    pub env: &'a [(String, String)],
    pub env_remove: &'a [String],
}

/// Cloneable handle: sessions live behind an Arc so chain runners and the
/// Tauri state can share one manager.
#[derive(Clone, Default)]
pub struct PtyManager {
    sessions: Arc<Mutex<HashMap<String, PtySession>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

impl PtyManager {
    /// Spawns the shell and returns its pid. Output and exit code are reported
    /// from a reader thread, like the app's PTY data events.
    pub fn spawn(
        &self,
        options: SpawnOptions<'_>,
        on_output: OutputHandler,
        on_exit: ExitHandler
    ) -> Result<u32, String> {
        let pair = native_pty_system()
            .openpty(PtySize { rows: options.rows, cols: options.cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|error| error.to_string())?;

        let mut command = CommandBuilder::new(options.shell);
        for arg in options.args {
            command.arg(arg);
        }
        command.cwd(options.cwd);
        for (key, value) in options.env {
            command.env(key, value);
        }
        for key in options.env_remove {
            command.env_remove(key);
        }

        let mut child = pair.slave.spawn_command(command).map_err(|error| error.to_string())?;
        let pid = child.process_id().unwrap_or(0);
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().map_err(|error| error.to_string())?;
        let writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(|error| error.to_string())?));
        let killer = child.clone_killer();
        let id = options.id.to_string();
        let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        self.sessions.lock().unwrap().insert(id.clone(), PtySession { master: pair.master, writer, killer, pid, generation });

        let sessions = Arc::clone(&self.sessions);
        let cleanup_id = id.clone();
        std::thread::spawn(move || {
            let pipe = Arc::new(OutputPipe::default());
            let reporter = {
                let pipe = Arc::clone(&pipe);
                let id = id.clone();
                std::thread::spawn(move || pipe.drain(|chunk| on_output(&id, chunk)))
            };
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    // EIO after the child exits ends the stream on Unix.
                    Ok(0) | Err(_) => break,
                    Ok(read) => pipe.push(&buffer[..read]),
                }
            }
            // The exit is reported after the last of the output.
            pipe.close();
            let _ = reporter.join();
            let code = child.wait().map(|status| status.exit_code() as i32).unwrap_or(-1);
            // Forget the session so a later kill can never signal a recycled pid.
            if let Ok(mut sessions) = sessions.lock() {
                if sessions.get(&cleanup_id).map(|session| session.generation) == Some(generation) {
                    sessions.remove(&cleanup_id);
                }
            }
            on_exit(&id, code);
        });

        Ok(pid)
    }

    pub fn write(&self, id: &str, data: &str) -> Result<(), String> {
        // Look the writer up, then release the sessions lock before the
        // blocking IO so kill/resize stay responsive.
        let writer = {
            let sessions = self.sessions.lock().unwrap();
            Arc::clone(&sessions.get(id).ok_or_else(|| format!("Unknown pty: {id}"))?.writer)
        };
        let mut writer = writer.lock().unwrap();
        writer.write_all(data.as_bytes()).map_err(|error| error.to_string())?;
        writer.flush().map_err(|error| error.to_string())
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(id).ok_or_else(|| format!("Unknown pty: {id}"))?;
        session
            .master
            .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|error| error.to_string())
    }

    pub fn is_live(&self, id: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(id)
    }

    pub fn kill(&self, id: &str) -> Result<(), String> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| format!("Unknown pty: {id}"))?;
        #[cfg(target_os = "windows")]
        close_windows_session(session);
        #[cfg(not(target_os = "windows"))]
        {
            kill_process_tree(session.pid);
            // The child is usually gone already; closing the pty is best-effort.
            let mut session = session;
            let _ = session.killer.kill();
        }
        Ok(())
    }

    /// Kill every live pty before the process exits.
    pub fn shutdown(&self) {
        let ids: Vec<String> = self.sessions.lock().unwrap().keys().cloned().collect();
        for id in ids {
            let _ = self.kill(&id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    struct Harness {
        manager: PtyManager,
        output: Arc<Mutex<String>>,
        exits: mpsc::Receiver<i32>,
    }

    fn start(args: &[&str]) -> Harness {
        let manager = PtyManager::default();
        let output = Arc::new(Mutex::new(String::new()));
        let (exit_tx, exits) = mpsc::channel();
        let collected = Arc::clone(&output);
        let id = "test";
        let env = vec![("TERM".to_string(), "xterm-256color".to_string()), ("PS1".to_string(), "$ ".to_string())];
        manager
            .spawn(
                SpawnOptions { id, shell: "bash", args: args.iter().map(|arg| arg.to_string()).collect(), cwd: "/tmp", cols: 80, rows: 24, env: &env, env_remove: &[] },
                Arc::new(move |_id, chunk| collected.lock().unwrap().push_str(chunk)),
                Arc::new(move |_id, code| {
                    let _ = exit_tx.send(code);
                })
            )
            .expect("spawn");
        Harness { manager, output, exits }
    }

    #[test]
    #[cfg(unix)]
    fn streams_output_and_reports_the_exit_code() {
        let harness = start(&["--norc", "-i"]);
        harness.manager.write("test", "echo round-trip-ok\nexit 3\n").expect("write");
        assert_eq!(harness.exits.recv_timeout(Duration::from_secs(10)).expect("exit event"), 3);
        assert!(harness.output.lock().unwrap().contains("round-trip-ok"));
    }

    #[test]
    #[cfg(unix)]
    fn batches_a_flood_without_losing_or_splitting_output() {
        let manager = PtyManager::default();
        let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
        let (exit_tx, exits) = mpsc::channel();
        let collected = Arc::clone(&chunks);
        let args = vec!["--norc".to_string(), "-c".to_string(), "for i in $(seq 1 20000); do echo \"$i é✓😀\"; done".to_string()];
        manager
            .spawn(
                SpawnOptions { id: "flood", shell: "bash", args, cwd: "/tmp", cols: 80, rows: 24, env: &[], env_remove: &[] },
                Arc::new(move |_id, chunk| collected.lock().unwrap().push(chunk.to_string())),
                Arc::new(move |_id, code| {
                    let _ = exit_tx.send(code);
                })
            )
            .expect("spawn");
        assert_eq!(exits.recv_timeout(Duration::from_secs(20)).expect("exit event"), 0);
        // Everything arrived before the exit was reported.
        let chunks = chunks.lock().unwrap();
        let output = chunks.concat();
        assert!(!output.contains('\u{FFFD}'));
        let expected: String = (1..=20000).map(|line| format!("{line} é✓😀\r\n")).collect();
        assert_eq!(output, expected);
        assert!(chunks.len() < 2000, "{} deliveries", chunks.len());
    }

    #[test]
    fn finds_unfinished_characters_at_the_end() {
        assert_eq!(complete_utf8_length(b"plain"), 5);
        assert_eq!(complete_utf8_length("né".as_bytes()), 3);
        assert_eq!(complete_utf8_length(&"né".as_bytes()[..2]), 1);
        assert_eq!(complete_utf8_length(&"a😀".as_bytes()[..4]), 1);
        assert_eq!(complete_utf8_length(&[b'a', 0xFF]), 2);
        assert_eq!(complete_utf8_length(&[]), 0);
    }

    #[test]
    #[cfg(unix)]
    fn resize_reaches_the_shell() {
        let harness = start(&["--norc", "-i"]);
        std::thread::sleep(Duration::from_millis(200));
        harness.manager.resize("test", 120, 40).expect("resize");
        harness.manager.write("test", "stty size\nexit 0\n").expect("write");
        harness.exits.recv_timeout(Duration::from_secs(10)).expect("exit event");
        assert!(harness.output.lock().unwrap().contains("40 120"));
    }

    #[test]
    #[cfg(unix)]
    fn kill_ends_the_session() {
        let harness = start(&["--norc", "-i"]);
        std::thread::sleep(Duration::from_millis(200));
        harness.manager.kill("test").expect("kill");
        assert!(harness.exits.recv_timeout(Duration::from_secs(10)).is_ok());
    }
}
