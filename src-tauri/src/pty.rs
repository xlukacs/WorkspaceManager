// PTY core for the Tauri spike: the Rust counterpart of src/main/services/terminalManager.ts.
// Spawn a shell in a pty, stream output, write input, resize and kill it.
// Deliberately free of Tauri types so it can be unit-tested headless.
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

pub type OutputHandler = Arc<dyn Fn(&str, &str) + Send + Sync>;
pub type ExitHandler = Arc<dyn Fn(&str, i32) + Send + Sync>;

struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    pid: u32,
}

/// Stop the whole process tree, not just the shell. A dev server's children
/// outlive the shell otherwise, exactly like the Electron app's processTree.ts.
fn kill_process_tree(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let group = format!("-{pid}");
        let _ = std::process::Command::new("kill").args(["-TERM", &group]).status();
        let _ = std::process::Command::new("kill").args(["-KILL", &group]).status();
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
}

/// Cloneable handle: sessions live behind an Arc so chain runners and the
/// Tauri state can share one manager.
#[derive(Clone, Default)]
pub struct PtyManager {
    sessions: Arc<Mutex<HashMap<String, PtySession>>>,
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

        let mut child = pair.slave.spawn_command(command).map_err(|error| error.to_string())?;
        let pid = child.process_id().unwrap_or(0);
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().map_err(|error| error.to_string())?;
        let writer = pair.master.take_writer().map_err(|error| error.to_string())?;
        let killer = child.clone_killer();
        let id = options.id.to_string();

        self.sessions.lock().unwrap().insert(id.clone(), PtySession { master: pair.master, writer, killer, pid });

        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    // EIO after the child exits ends the stream on Unix.
                    Ok(0) | Err(_) => break,
                    Ok(read) => on_output(&id, &String::from_utf8_lossy(&buffer[..read])),
                }
            }
            let code = child.wait().map(|status| status.exit_code() as i32).unwrap_or(-1);
            on_exit(&id, code);
        });

        Ok(pid)
    }

    pub fn write(&self, id: &str, data: &str) -> Result<(), String> {
        let mut sessions = self.sessions.lock().unwrap();
        let session = sessions.get_mut(id).ok_or_else(|| format!("Unknown pty: {id}"))?;
        session.writer.write_all(data.as_bytes()).map_err(|error| error.to_string())?;
        session.writer.flush().map_err(|error| error.to_string())
    }

    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let sessions = self.sessions.lock().unwrap();
        let session = sessions.get(id).ok_or_else(|| format!("Unknown pty: {id}"))?;
        session
            .master
            .resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|error| error.to_string())
    }

    pub fn kill(&self, id: &str) -> Result<(), String> {
        let mut session = self
            .sessions
            .lock()
            .unwrap()
            .remove(id)
            .ok_or_else(|| format!("Unknown pty: {id}"))?;
        session.killer.kill().map_err(|error| error.to_string())?;
        kill_process_tree(session.pid);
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
                SpawnOptions { id, shell: "bash", args: args.iter().map(|arg| arg.to_string()).collect(), cwd: "/tmp", cols: 80, rows: 24, env: &env },
                Arc::new(move |_id, chunk| collected.lock().unwrap().push_str(chunk)),
                Arc::new(move |_id, code| {
                    let _ = exit_tx.send(code);
                })
            )
            .expect("spawn");
        Harness { manager, output, exits }
    }

    fn wait_for(output: &Arc<Mutex<String>>, needle: &str) {
        for _ in 0..100 {
            if output.lock().unwrap().contains(needle) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for {needle:?} in {:?}", output.lock().unwrap());
    }

    #[test]
    fn streams_output_and_reports_the_exit_code() {
        let harness = start(&["--norc", "-i"]);
        harness.manager.write("test", "echo round-trip-ok\nexit 3\n").expect("write");
        assert_eq!(harness.exits.recv_timeout(Duration::from_secs(10)).expect("exit event"), 3);
        assert!(harness.output.lock().unwrap().contains("round-trip-ok"));
    }

    #[test]
    fn resize_reaches_the_shell() {
        let harness = start(&["--norc", "-i"]);
        std::thread::sleep(Duration::from_millis(200));
        harness.manager.resize("test", 120, 40).expect("resize");
        harness.manager.write("test", "stty size\nexit 0\n").expect("write");
        harness.exits.recv_timeout(Duration::from_secs(10)).expect("exit event");
        assert!(harness.output.lock().unwrap().contains("40 120"));
    }

    #[test]
    fn kill_ends_the_session() {
        let harness = start(&["--norc", "-i"]);
        std::thread::sleep(Duration::from_millis(200));
        harness.manager.kill("test").expect("kill");
        assert!(harness.exits.recv_timeout(Duration::from_secs(10)).is_ok());
    }
}
